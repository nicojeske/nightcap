//! The captured picture as the encoder's frames: D3D11 frames for `hevc_nvenc`, or in an e2e build (the VM
//! has no GPU) frames in memory for libx264.

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;

use super::capture::{Latest, WindowCapture};
use crate::encode::{VideoEncoder, VideoSettings};

#[cfg(not(feature = "e2e-cpu-encoder"))]
pub use nvenc::Frames;
#[cfg(feature = "e2e-cpu-encoder")]
pub use x264::Frames;

#[cfg(not(feature = "e2e-cpu-encoder"))]
mod nvenc {
    use std::ffi::c_void;

    use anyhow::bail;
    use ffmpeg::ffi;
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_BOX, ID3D11Texture2D};
    use windows::core::Interface;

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

    /// FFmpeg's pool of D3D11 textures on the capture's device.
    pub struct Frames {
        device: *mut ffi::AVBufferRef,
        frames: *mut ffi::AVBufferRef,
    }

    impl Frames {
        /// The encoder for pictures of `settings`' size from `capture`, and its frames.
        pub fn open(capture: &WindowCapture, settings: VideoSettings) -> Result<(Frames, VideoEncoder)> {
            let mut out = Frames { device: std::ptr::null_mut(), frames: std::ptr::null_mut() };
            // SAFETY: FFmpeg allocates the contexts; the device reference passed in is FFmpeg's to release
            unsafe {
                out.device = ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
                if out.device.is_null() {
                    bail!("FFmpeg has no Direct3D 11 device");
                }
                let device = (*out.device).data.cast::<ffi::AVHWDeviceContext>();
                (*(*device).hwctx.cast::<DeviceContext>()).device = capture.device.clone().into_raw();
                if ffi::av_hwdevice_ctx_init(out.device) < 0 {
                    bail!("FFmpeg can't use the capture's Direct3D 11 device");
                }
                out.frames = ffi::av_hwframe_ctx_alloc(out.device);
                if out.frames.is_null() {
                    bail!("no Direct3D 11 frames");
                }
                let frames = (*out.frames).data.cast::<ffi::AVHWFramesContext>();
                (*frames).format = ffi::AVPixelFormat::AV_PIX_FMT_D3D11;
                (*frames).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_BGRA;
                (*frames).width = settings.width as i32;
                (*frames).height = settings.height as i32;
                (*(*frames).hwctx.cast::<FramesContext>()).bind_flags = D3D11_BIND_RENDER_TARGET.0 as u32;
                if ffi::av_hwframe_ctx_init(out.frames) < 0 {
                    bail!("can't make Direct3D 11 frames of {}x{}", settings.width, settings.height);
                }
            }
            // SAFETY: the frames context was just initialised and lives as long as `out`
            let encoder = unsafe { VideoEncoder::open_nvenc(settings, ffmpeg::format::Pixel::D3D11, out.frames) }
                .context("opening NVENC")?;
            Ok((out, encoder))
        }

        /// A frame holding the picture `latest`.
        pub fn frame(&mut self, capture: &WindowCapture, latest: &Latest) -> Result<ffmpeg::frame::Video> {
            let source = latest.texture.as_ref().context("no picture yet")?;
            let mut frame = ffmpeg::frame::Video::empty();
            // SAFETY: an empty frame to fill; data[0] is then a texture of the pool, data[1] its index
            unsafe {
                if ffi::av_hwframe_get_buffer(self.frames, frame.as_mut_ptr(), 0) < 0 {
                    bail!("no free Direct3D 11 frame");
                }
                let raw = (*frame.as_mut_ptr()).data[0].cast::<c_void>();
                let texture = ID3D11Texture2D::from_raw_borrowed(&raw).context("a frame without a texture")?;
                let index = (*frame.as_mut_ptr()).data[1] as usize as u32;
                let area = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: frame.width().min(latest.width),
                    bottom: frame.height().min(latest.height),
                    back: 1,
                };
                capture.context.CopySubresourceRegion(texture, index, 0, 0, 0, source, 0, Some(&area));
            }
            Ok(frame)
        }
    }

    impl Drop for Frames {
        fn drop(&mut self) {
            // SAFETY: ours, or null
            unsafe {
                ffi::av_buffer_unref(&mut self.frames);
                ffi::av_buffer_unref(&mut self.device);
            }
        }
    }
}

#[cfg(feature = "e2e-cpu-encoder")]
mod x264 {
    use ffmpeg::ffi;
    use ffmpeg::software::scaling;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        ID3D11Texture2D,
    };

    use super::*;

    /// The picture read back and converted to YUV in memory.
    pub struct Frames {
        /// The texture the CPU reads, of the captured picture's size.
        staging: Option<(ID3D11Texture2D, u32, u32)>,
        scaler: scaling::Context,
        bgra: ffmpeg::frame::Video,
    }

    impl Frames {
        pub fn open(_capture: &WindowCapture, settings: VideoSettings) -> Result<(Frames, VideoEncoder)> {
            let (width, height) = (settings.width, settings.height);
            let mut scaler = scaling::Context::get(
                ffmpeg::format::Pixel::BGRA,
                width,
                height,
                ffmpeg::format::Pixel::YUV420P,
                width,
                height,
                scaling::Flags::BILINEAR,
            )?;
            // BT.709 in the limited range, as the encoder says
            // SAFETY: our context; the coefficient tables are FFmpeg's own
            unsafe {
                let bt709 = ffi::sws_getCoefficients(1);
                ffi::sws_setColorspaceDetails(scaler.as_mut_ptr(), bt709, 1, bt709, 0, 0, 1 << 16, 1 << 16);
            }
            let encoder = VideoEncoder::open_software("libx264", settings)?;
            let bgra = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::BGRA, width, height);
            Ok((Frames { staging: None, scaler, bgra }, encoder))
        }

        pub fn frame(&mut self, capture: &WindowCapture, latest: &Latest) -> Result<ffmpeg::frame::Video> {
            let source = latest.texture.as_ref().context("no picture yet")?;
            if self.staging.as_ref().is_none_or(|s| (s.1, s.2) != (latest.width, latest.height)) {
                let mut description = D3D11_TEXTURE2D_DESC::default();
                // SAFETY: an out parameter
                unsafe { source.GetDesc(&mut description) };
                let description = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..description
                };
                let mut texture = None;
                // SAFETY: a valid description and an out parameter
                unsafe { capture.device.CreateTexture2D(&description, None, Some(&mut texture))? };
                self.staging = Some((texture.context("no staging texture")?, latest.width, latest.height));
            }
            let (staging, ..) = self.staging.as_ref().context("no staging texture")?;
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: the textures match; the mapped rows are read within the sizes, then unmapped
            unsafe {
                capture.context.CopyResource(staging, source);
                capture.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let width = self.bgra.width().min(latest.width) as usize * 4;
                let rows = self.bgra.height().min(latest.height) as usize;
                let stride = self.bgra.stride(0);
                for y in 0..rows {
                    let row = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                    let row = std::slice::from_raw_parts(row, width);
                    self.bgra.data_mut(0)[y * stride..y * stride + width].copy_from_slice(row);
                }
                capture.context.Unmap(staging, 0);
            }
            let mut frame = ffmpeg::frame::Video::empty();
            self.scaler.run(&self.bgra, &mut frame)?;
            Ok(frame)
        }
    }
}
