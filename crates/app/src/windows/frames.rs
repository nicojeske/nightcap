//! The captured picture as the encoder's NV12 frames (`convert`): D3D11 frames for NVENC, or in an e2e build
//! (the VM has no GPU) frames in memory for libx264.

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;

use super::capture::{Latest, WindowCapture, d3d_device};
use super::convert::Converter;
use crate::encode::{self, Codec, VideoEncoder, VideoSettings};
use crate::probe::Probe;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface as _;

fn converter(capture: &WindowCapture, settings: VideoSettings) -> Result<Converter> {
    let size = (settings.width, settings.height);
    Converter::new(&capture.device, &capture.context, size, capture.source, capture.paper_white)
}

#[cfg(not(feature = "e2e-cpu-encoder"))]
pub use nvenc::Frames;
#[cfg(not(feature = "e2e-cpu-encoder"))]
use nvenc::try_codec;
#[cfg(feature = "e2e-cpu-encoder")]
pub use x264::Frames;
#[cfg(feature = "e2e-cpu-encoder")]
use x264::try_codec;

/// The graphics adapter and what it encodes: a few frames go through each encoder.
pub fn probe() -> Probe {
    let gpu = adapter_name().map_err(|e| log::info!("no graphics adapter: {e:#}")).ok();
    let encodes = |codec, name| try_codec(codec).map_err(|e| log::info!("no {name} here: {e:#}")).is_ok();
    Probe { gpu, hevc: encodes(Codec::Hevc, "HEVC"), av1: encodes(Codec::Av1, "AV1") }
}

/// Of the adapter the capture's device is on.
fn adapter_name() -> Result<String> {
    let (device, _) = d3d_device()?;
    // SAFETY: a live device; the adapter describes itself into the returned value
    let description = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? };
    let name = description.Description;
    let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..length]))
}

#[cfg(not(feature = "e2e-cpu-encoder"))]
mod nvenc {
    use std::ffi::c_void;

    use anyhow::bail;
    use ffmpeg::ffi;
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, ID3D11Device, ID3D11Texture2D};

    use super::*;

    /// `AVD3D11VADeviceContext` of `libavutil/hwcontext_d3d11va.h`, which the bindings leave out.
    #[repr(C)]
    struct DeviceContext {
        device: *mut c_void,
        // the rest FFmpeg fills from the device
    }

    /// `AVD3D11VAFramesContext` of the same header.
    #[repr(C)]
    struct FramesContext {
        texture: *mut c_void,
        bind_flags: u32,
        misc_flags: u32,
        texture_infos: *mut c_void,
    }

    /// Ok if `codec`'s NVENC encoder on the graphics device takes frames and gives packets.
    pub fn try_codec(codec: Codec) -> Result<()> {
        ffmpeg::init()?;
        let (device, _) = d3d_device()?;
        let settings = VideoSettings::probe(codec);
        let pool = Pool::new(&device, settings)?;
        // SAFETY: the frames context was just initialised and lives as long as `pool`
        let mut encoder = unsafe { VideoEncoder::open_nvenc(settings, ffmpeg::format::Pixel::D3D11, pool.frames) }?;
        encode::encode_a_few(&mut encoder, || {
            let mut frame = ffmpeg::frame::Video::empty();
            // SAFETY: an empty frame to fill from the pool
            if unsafe { ffi::av_hwframe_get_buffer(pool.frames, frame.as_mut_ptr(), 0) } < 0 {
                bail!("no free Direct3D 11 frame");
            }
            Ok(frame)
        })
    }

    /// FFmpeg's pool of NV12 textures on a Direct3D 11 device.
    struct Pool {
        device: *mut ffi::AVBufferRef,
        frames: *mut ffi::AVBufferRef,
    }

    impl Pool {
        fn new(d3d: &ID3D11Device, settings: VideoSettings) -> Result<Pool> {
            let mut out = Pool { device: std::ptr::null_mut(), frames: std::ptr::null_mut() };
            // SAFETY: FFmpeg allocates the contexts; the device reference passed in is FFmpeg's to release
            unsafe {
                out.device = ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
                if out.device.is_null() {
                    bail!("FFmpeg has no Direct3D 11 device");
                }
                let device = (*out.device).data.cast::<ffi::AVHWDeviceContext>();
                (*(*device).hwctx.cast::<DeviceContext>()).device = d3d.clone().into_raw();
                if ffi::av_hwdevice_ctx_init(out.device) < 0 {
                    bail!("FFmpeg can't use the capture's Direct3D 11 device");
                }
                out.frames = ffi::av_hwframe_ctx_alloc(out.device);
                if out.frames.is_null() {
                    bail!("no Direct3D 11 frames");
                }
                let frames = (*out.frames).data.cast::<ffi::AVHWFramesContext>();
                (*frames).format = ffi::AVPixelFormat::AV_PIX_FMT_D3D11;
                (*frames).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
                (*frames).width = settings.width as i32;
                (*frames).height = settings.height as i32;
                (*(*frames).hwctx.cast::<FramesContext>()).bind_flags = D3D11_BIND_RENDER_TARGET.0 as u32;
                if ffi::av_hwframe_ctx_init(out.frames) < 0 {
                    bail!("can't make Direct3D 11 frames of {}x{}", settings.width, settings.height);
                }
            }
            Ok(out)
        }
    }

    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: ours, or null
            unsafe {
                ffi::av_buffer_unref(&mut self.frames);
                ffi::av_buffer_unref(&mut self.device);
            }
        }
    }

    /// The converted picture in FFmpeg's textures on the capture's device.
    pub struct Frames {
        converter: Converter,
        pool: Pool,
    }

    impl Frames {
        /// The encoder for pictures of `settings`' size from `capture`, and its frames.
        pub fn open(capture: &WindowCapture, settings: VideoSettings) -> Result<(Frames, VideoEncoder)> {
            let out = Frames { converter: converter(capture, settings)?, pool: Pool::new(&capture.device, settings)? };
            let encoder = encode::open_or_fall_back(settings, |settings| {
                // SAFETY: the frames context was just initialised and lives as long as `out`
                unsafe { VideoEncoder::open_nvenc(settings, ffmpeg::format::Pixel::D3D11, out.pool.frames) }
            })?;
            Ok((out, encoder))
        }

        /// A frame holding the picture `latest`.
        pub fn frame(&mut self, capture: &WindowCapture, latest: &Latest) -> Result<ffmpeg::frame::Video> {
            let picture = latest.texture.as_ref().context("no picture yet")?;
            let converted = self.converter.convert(&capture.device, picture)?;
            let mut frame = ffmpeg::frame::Video::empty();
            // SAFETY: an empty frame to fill; data[0] is then a texture of the pool, data[1] its index
            unsafe {
                if ffi::av_hwframe_get_buffer(self.pool.frames, frame.as_mut_ptr(), 0) < 0 {
                    bail!("no free Direct3D 11 frame");
                }
                let raw = (*frame.as_mut_ptr()).data[0].cast::<c_void>();
                let texture = ID3D11Texture2D::from_raw_borrowed(&raw).context("a frame without a texture")?;
                let index = (*frame.as_mut_ptr()).data[1] as usize as u32;
                capture.context.CopySubresourceRegion(texture, index, 0, 0, 0, converted, 0, None);
            }
            Ok(frame)
        }
    }
}

#[cfg(feature = "e2e-cpu-encoder")]
mod x264 {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_FLAG, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING, ID3D11Texture2D,
    };

    use super::*;

    /// libx264 stands in for NVENC's HEVC; the CPU build has no AV1 to offer.
    pub fn try_codec(codec: Codec) -> Result<()> {
        anyhow::ensure!(codec == Codec::Hevc, "no NVENC in this build");
        let settings = VideoSettings::probe(codec);
        let mut encoder = VideoEncoder::open_software("libx264", settings, ffmpeg::format::Pixel::NV12)?;
        encode::encode_a_few(&mut encoder, || {
            Ok(ffmpeg::frame::Video::new(ffmpeg::format::Pixel::NV12, settings.width, settings.height))
        })
    }

    /// The converted picture read back into memory.
    pub struct Frames {
        converter: Converter,
        /// The texture the CPU reads.
        staging: ID3D11Texture2D,
        size: (u32, u32),
    }

    impl Frames {
        pub fn open(capture: &WindowCapture, settings: VideoSettings) -> Result<(Frames, VideoEncoder)> {
            let converter = converter(capture, settings)?;
            // any NV12 picture of the converter's has this description
            let description = D3D11_TEXTURE2D_DESC {
                Width: settings.width,
                Height: settings.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: D3D11_BIND_FLAG(0).0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            // SAFETY: a valid description and an out parameter
            unsafe { capture.device.CreateTexture2D(&description, None, Some(&mut staging))? };
            let encoder = encode::open_or_fall_back(settings, |settings| {
                VideoEncoder::open_software("libx264", settings, ffmpeg::format::Pixel::NV12)
            })?;
            let size = (settings.width, settings.height);
            Ok((Frames { converter, staging: staging.context("no staging texture")?, size }, encoder))
        }

        pub fn frame(&mut self, capture: &WindowCapture, latest: &Latest) -> Result<ffmpeg::frame::Video> {
            let picture = latest.texture.as_ref().context("no picture yet")?;
            let converted = self.converter.convert(&capture.device, picture)?;
            let (width, height) = (self.size.0 as usize, self.size.1 as usize);
            let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::NV12, self.size.0, self.size.1);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: the textures match; the mapped rows (the luma's, then half as many of chroma) are read
            // within the sizes, then unmapped
            unsafe {
                capture.context.CopyResource(&self.staging, converted);
                capture.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let pitch = map.RowPitch as usize;
                for (plane, (first, rows)) in [(0, height), (height, height / 2)].into_iter().enumerate() {
                    let stride = frame.stride(plane);
                    for y in 0..rows {
                        let row = map.pData.cast::<u8>().add((first + y) * pitch);
                        let row = std::slice::from_raw_parts(row, width);
                        frame.data_mut(plane)[y * stride..y * stride + width].copy_from_slice(row);
                    }
                }
                capture.context.Unmap(&self.staging, 0);
            }
            Ok(frame)
        }
    }
}
