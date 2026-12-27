//! The video encoder: NVENC's settings, and the little of FFmpeg's API it takes. Platform-neutral: each
//! platform brings its own GPU frames (`hw_frames`) to it.

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;

/// What a Recording's video is encoded as.
#[derive(Clone, Copy, Debug)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// The Standard quality's rate: about 3 Mbit/s per megapixel, with a floor for tiny windows.
pub fn standard_bitrate(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) * 3).max(2_000_000)
}

/// An open video encoder. Frames go in with their frame number as pts; packets come out in `1/fps`.
pub struct VideoEncoder {
    encoder: ffmpeg::encoder::Video,
    pub bitrate: u64,
    pub settings: VideoSettings,
}

impl VideoEncoder {
    /// `hevc_nvenc` over GPU frames from `hw_frames` (an `AVHWFramesContext`), whose pixel format is `format`.
    ///
    /// # Safety
    /// `hw_frames` must point to an initialised `AVBufferRef` of an `AVHWFramesContext`.
    pub unsafe fn open_nvenc(
        settings: VideoSettings,
        format: ffmpeg::format::Pixel,
        hw_frames: *mut ffi::AVBufferRef,
    ) -> Result<Self> {
        let options = [("preset", "p4"), ("tune", "ll"), ("rc", "vbr"), ("forced-idr", "1"), ("no-scenecut", "1")];
        Self::open("hevc_nvenc", settings, format, Some(hw_frames), &options)
    }

    /// A software encoder over YUV420P frames, for tests and the e2e-only CPU build.
    pub fn open_software(name: &str, settings: VideoSettings) -> Result<Self> {
        // no extra keyframes at scene cuts: chunks are cut at the keyframes (x264 and x265 take their own option)
        let options = [("preset", "ultrafast"), ("sc_threshold", "0"), ("x265-params", "log-level=error:scenecut=0")];
        Self::open(name, settings, ffmpeg::format::Pixel::YUV420P, None, &options)
    }

    fn open(
        name: &str,
        settings: VideoSettings,
        format: ffmpeg::format::Pixel,
        hw_frames: Option<*mut ffi::AVBufferRef>,
        options: &[(&str, &str)],
    ) -> Result<Self> {
        ffmpeg::init()?;
        let codec = ffmpeg::encoder::find_by_name(name).with_context(|| format!("FFmpeg has no encoder {name}"))?;
        let mut video = ffmpeg::codec::context::Context::new_with_codec(codec).encoder().video()?;
        let bitrate = standard_bitrate(settings.width, settings.height);
        video.set_width(settings.width);
        video.set_height(settings.height);
        video.set_format(format);
        video.set_time_base((1, settings.fps as i32));
        video.set_frame_rate(Some((settings.fps as i32, 1)));
        // a keyframe at every 3 s chunk boundary
        video.set_gop(settings.fps * 3);
        video.set_max_b_frames(0);
        video.set_bit_rate(bitrate as usize);
        video.set_max_bit_rate((bitrate * 3 / 2) as usize);
        video.set_colorspace(ffmpeg::color::Space::BT709);
        video.set_color_range(ffmpeg::color::Range::MPEG);
        // SAFETY: the context is ours and not yet open
        unsafe {
            let raw = video.as_mut_ptr();
            (*raw).color_primaries = ffi::AVColorPrimaries::AVCOL_PRI_BT709;
            (*raw).color_trc = ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            (*raw).rc_buffer_size = (bitrate * 2).min(i32::MAX as u64) as i32;
            // the muxer wants the parameter sets in the init segment
            (*raw).flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            if let Some(frames) = hw_frames {
                (*raw).hw_frames_ctx = ffi::av_buffer_ref(frames);
            }
        }
        let options: ffmpeg::Dictionary = options.iter().copied().collect();
        let encoder = video.open_as_with(codec, options).with_context(|| format!("opening {name}"))?;
        Ok(VideoEncoder { encoder, bitrate, settings })
    }

    pub fn parameters(&self) -> ffmpeg::codec::Parameters {
        ffmpeg::codec::Parameters::from(&self.encoder)
    }

    pub fn encode(&mut self, frame: &ffmpeg::frame::Video) -> Result<Vec<ffmpeg::Packet>> {
        self.encoder.send_frame(frame)?;
        self.drain()
    }

    /// The packets still inside the encoder; no more frames can be sent after this.
    pub fn finish(&mut self) -> Result<Vec<ffmpeg::Packet>> {
        self.encoder.send_eof()?;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<ffmpeg::Packet>> {
        let mut out = vec![];
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => out.push(packet),
                Err(ffmpeg::Error::Eof) => break,
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }
}
