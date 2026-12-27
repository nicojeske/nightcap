//! The GPU pass between the captured picture and the encoder (`colour`): the picture drawn into an NV12
//! texture, tone-mapped first if the window is captured in HDR. Works on any Direct3D 11.1 device, WARP too.

use anyhow::{Context as _, Result, bail};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_RENDER_TARGET_VIEW_DESC,
    D3D11_RENDER_TARGET_VIEW_DESC_0, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::core::{PCSTR, s};

#[cfg(test)]
use crate::colour::PAPER_WHITE_NITS;
use crate::colour::{self, Source};

const HEAD: &str = "
Texture2D<float4> source : register(t0);
cbuffer Settings : register(b0) { int mode; float paper_white; float2 unused; };
";
const MAIN: &str = "
float4 vertex_main(uint i : SV_VertexID) : SV_Position {
    // clockwise: Direct3D's default rasterizer culls the other winding
    return float4(float((i & 2) << 1) - 1.0, float((i & 1) << 2) - 1.0, 0.0, 1.0);
}
float3 sdr_at(int2 at) {
    return to_sdr(source.Load(int3(at, 0)).rgb, mode, paper_white);
}
float4 luma_main(float4 position : SV_Position) : SV_Target {
    return float4(luma(sdr_at(int2(position.xy))), 0.0, 0.0, 1.0);
}
float4 chroma_main(float4 position : SV_Position) : SV_Target {
    int2 at = 2 * int2(position.xy);
    float3 sum = sdr_at(at) + sdr_at(at + int2(1, 0)) + sdr_at(at + int2(0, 1)) + sdr_at(at + int2(1, 1));
    return float4(chroma(sum / 4.0), 0.0, 1.0);
}
";

/// The constant buffer's content.
#[repr(C)]
struct Settings {
    mode: i32,
    paper_white: f32,
    unused: [f32; 2],
}

pub struct Converter {
    context: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    /// The luma plane's, then the chroma plane's.
    pixel: [ID3D11PixelShader; 2],
    planes: [ID3D11RenderTargetView; 2],
    settings: ID3D11Buffer,
    target: ID3D11Texture2D,
    size: (u32, u32),
}

impl Converter {
    /// For pictures of `width` x `height` (even), read as `source` with `paper_white` nits as SDR's white.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        (width, height): (u32, u32),
        source: Source,
        paper_white: f32,
    ) -> Result<Converter> {
        let code = format!("{HEAD}{}{MAIN}", colour::SHADER);
        let vertex = compile(&code, s!("vertex_main"), s!("vs_5_0"))?;
        let pixel = [compile(&code, s!("luma_main"), s!("ps_5_0"))?, compile(&code, s!("chroma_main"), s!("ps_5_0"))?];
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let settings = Settings { mode: source.mode(), paper_white, unused: [0.0; 2] };
        let buffer = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Settings>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: (&raw const settings).cast(), ..Default::default() };
        // SAFETY: valid descriptions and out parameters; the initial data outlives the call
        unsafe {
            let (mut vs, mut luma, mut chroma, mut target, mut constants) = (None, None, None, None, None);
            device.CreateVertexShader(bytes(&vertex), None, Some(&mut vs))?;
            device.CreatePixelShader(bytes(&pixel[0]), None, Some(&mut luma))?;
            device.CreatePixelShader(bytes(&pixel[1]), None, Some(&mut chroma))?;
            device.CreateTexture2D(&description, None, Some(&mut target)).context("no NV12 render target")?;
            device.CreateBuffer(&buffer, Some(&data), Some(&mut constants))?;
            let target: ID3D11Texture2D = target.context("no texture")?;
            Ok(Converter {
                context: context.clone(),
                vertex: vs.context("no vertex shader")?,
                pixel: [luma.context("no pixel shader")?, chroma.context("no pixel shader")?],
                planes: [
                    plane(device, &target, DXGI_FORMAT_R8_UNORM)?,
                    plane(device, &target, DXGI_FORMAT_R8G8_UNORM)?,
                ],
                settings: constants.context("no constant buffer")?,
                target,
                size: (width, height),
            })
        }
    }

    /// `picture` as NV12: the texture stays this converter's, overwritten by the next call. What lies outside
    /// a smaller picture is black.
    pub fn convert(&self, device: &ID3D11Device, picture: &ID3D11Texture2D) -> Result<&ID3D11Texture2D> {
        let (width, height) = self.size;
        let mut view = None;
        // SAFETY: objects of one device; the views are unbound again below
        unsafe {
            device.CreateShaderResourceView(picture, None, Some(&mut view))?;
            let context = &self.context;
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.settings.clone())]));
            context.PSSetShaderResources(0, Some(&[view]));
            for (i, (w, h)) in [(width, height), (width / 2, height / 2)].into_iter().enumerate() {
                let viewport =
                    D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() };
                context.OMSetRenderTargets(Some(&[Some(self.planes[i].clone())]), None);
                context.RSSetViewports(Some(&[viewport]));
                context.PSSetShader(&self.pixel[i], None);
                context.Draw(3, 0);
            }
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(&self.target)
    }
}

/// The view of the NV12 texture's plane that `format` names (R8: luma, R8G8: chroma).
fn plane(device: &ID3D11Device, texture: &ID3D11Texture2D, format: DXGI_FORMAT) -> Result<ID3D11RenderTargetView> {
    let description = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0::default(),
    };
    let mut view = None;
    // SAFETY: a valid description and an out parameter
    unsafe { device.CreateRenderTargetView(texture, Some(&description), Some(&mut view))? };
    view.context("no view of the NV12 plane")
}

fn compile(code: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let (mut blob, mut errors) = (None, None);
    // SAFETY: the source and its length; out parameters
    let compiled = unsafe {
        D3DCompile(
            code.as_ptr().cast(),
            code.len(),
            PCSTR::null(),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut blob,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        let why = errors.map_or_else(String::new, |b| String::from_utf8_lossy(bytes(&b)).into_owned());
        bail!("can't compile a shader: {e} {why}");
    }
    blob.context("no shader")
}

fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob's own buffer and size, borrowed with it
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};

    use super::super::capture::d3d_device;
    use super::*;

    /// The luma and the chroma pair of a picture of one colour, `pixel`, after conversion.
    fn converted(format: DXGI_FORMAT, pixel: &[u8], source: Source, paper_white: f32) -> [u8; 3] {
        let (device, context) = d3d_device().unwrap();
        let data: Vec<u8> = pixel.repeat(8 * 8);
        let description = D3D11_TEXTURE2D_DESC {
            Width: 8,
            Height: 8,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            SysMemPitch: (8 * pixel.len()) as u32,
            ..Default::default()
        };
        let converter = Converter::new(&device, &context, (8, 8), source, paper_white).unwrap();
        // SAFETY: valid descriptions, data of the texture's size; the mapped rows are read within the sizes
        unsafe {
            let mut picture = None;
            device.CreateTexture2D(&description, Some(&initial), Some(&mut picture)).unwrap();
            let out = converter.convert(&device, &picture.unwrap()).unwrap();
            let mut staging_description = D3D11_TEXTURE2D_DESC::default();
            out.GetDesc(&mut staging_description);
            staging_description.Usage = D3D11_USAGE_STAGING;
            staging_description.BindFlags = 0;
            staging_description.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            device.CreateTexture2D(&staging_description, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            context.CopyResource(&staging, out);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let base = map.pData.cast::<u8>();
            let chroma = base.add(8 * map.RowPitch as usize);
            let value = [*base, *chroma, *chroma.add(1)];
            context.Unmap(&staging, 0);
            value
        }
    }

    fn near(got: [u8; 3], want: [u8; 3]) {
        assert!(got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1), "{got:?}, want {want:?}");
    }

    #[test]
    fn sdr_red_becomes_bt709_red() {
        let got = converted(DXGI_FORMAT_B8G8R8A8_UNORM, &[0, 0, 255, 255], Source::Sdr, PAPER_WHITE_NITS);
        near(got, [63, 102, 240]);
    }

    #[test]
    fn scrgb_half_red_is_srgb_encoded_and_not_tone_mapped() {
        // half of SDR white, as linear FP16: sRGB 0.735
        let half = |v: f32| match v {
            0.5 => 0x3800u16,
            1.0 => 0x3C00,
            _ => 0,
        };
        let pixel: Vec<u8> = [0.5, 0.0, 0.0, 1.0].into_iter().flat_map(|v| half(v).to_le_bytes()).collect();
        let got = converted(DXGI_FORMAT_R16G16B16A16_FLOAT, &pixel, Source::Scrgb, 80.0);
        near(got, [50, 109, 210]);
    }
}
