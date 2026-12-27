//! The video encoder: NVENC's settings, and the little of FFmpeg's API it takes. Platform-neutral: each
//! platform brings its own GPU frames (`hw_frames`) to it.

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;
use serde::{Deserialize, Serialize};

use crate::recording::mpd::TRACK_BITRATE;
use crate::recording::writer::TRACKS;

/// What a Recording's video is encoded as.
#[derive(Clone, Copy, Debug)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: Quality,
    pub codec: Codec,
}

impl VideoSettings {
    /// A small stream, to see whether the encoder works at all.
    pub fn probe(codec: Codec) -> VideoSettings {
        VideoSettings { width: 640, height: 360, fps: 60, quality: Quality::Standard, codec }
    }
}

/// How much of the Standard rate a Recording gets.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Low,
    #[default]
    Standard,
    High,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    #[default]
    Hevc,
    /// Only where `av1_nvenc` opens (RTX 40 and newer).
    Av1,
}

/// The video's target bit rate. Standard is about 3 Mbit/s per megapixel at 60 fps, with a floor for tiny
/// windows; Low and High are half and one and a half of it, AV1 takes 0.7 of HEVC's.
pub fn bitrate(width: u32, height: u32, quality: Quality, codec: Codec) -> u64 {
    let standard = (u64::from(width) * u64::from(height) * 3).max(2_000_000);
    let halves = match quality {
        Quality::Low => 1,
        Quality::Standard => 2,
        Quality::High => 3,
    };
    let tenths = match codec {
        Codec::Hevc => 10,
        Codec::Av1 => 7,
    };
    standard * halves * tenths / 20
}

/// What an hour of footage takes on disk at the video's `bitrate`, with the five Tracks, in GB.
pub fn gb_per_hour(bitrate: u64) -> f64 {
    let tracks = TRACKS as u64 * TRACK_BITRATE;
    (bitrate + tracks) as f64 * 3600.0 / 8e9
}

/// Why a worker couldn't record: NVENC wouldn't open (no NVIDIA GPU the Game renders on, an old driver, no
/// free session).
#[derive(Debug)]
pub struct NoNvenc;

impl std::fmt::Display for NoNvenc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NVENC won't open")
    }
}

/// The exit code of a worker that failed with `NoNvenc`.
pub const NO_NVENC_EXIT: u8 = 3;

/// The worker's exit code when writing the Recording failed because the disk is full.
pub const DISK_FULL_EXIT: u8 = 4;

/// Whether `error` came from a disk without room.
pub fn disk_full(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let io = cause.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull);
        // ENOSPC, the same number in Linux's and Windows' C libraries
        let ffmpeg =
            matches!(cause.downcast_ref::<ffmpeg_next::Error>(), Some(ffmpeg_next::Error::Other { errno: 28 }));
        io || ffmpeg
    })
}

/// Opens the encoder `settings` ask for with `open`; where AV1 doesn't open (before RTX 40), HEVC. Fails as
/// `NoNvenc`.
pub fn open_or_fall_back<T>(settings: VideoSettings, open: impl Fn(VideoSettings) -> Result<T>) -> Result<T> {
    let mut opened = open(settings);
    if settings.codec == Codec::Av1
        && let Err(e) = &opened
    {
        log::warn!("no AV1 here, recording HEVC: {e:#}");
        opened = open(VideoSettings { codec: Codec::Hevc, ..settings });
    }
    opened.context(NoNvenc)
}

/// Sends a few frames through `encoder`, to see that it really encodes; `frame` makes one of its size.
pub fn encode_a_few(encoder: &mut VideoEncoder, mut frame: impl FnMut() -> Result<ffmpeg::frame::Video>) -> Result<()> {
    let mut packets = 0;
    for n in 0..3 {
        let mut picture = frame()?;
        picture.set_pts(Some(n));
        packets += encoder.encode(&picture)?.len();
    }
    packets += encoder.finish()?.len();
    anyhow::ensure!(packets > 0, "the encoder gave nothing back");
    Ok(())
}

/// An open video encoder. Frames go in with their frame number as pts; packets come out in `1/fps`.
pub struct VideoEncoder {
    encoder: ffmpeg::encoder::Video,
    pub bitrate: u64,
    pub settings: VideoSettings,
}

impl VideoEncoder {
    /// NVENC (`hevc_nvenc` or `av1_nvenc`, as `settings` say) over GPU frames from `hw_frames` (an `AVHWFramesContext`), whose pixel format is `format`.
    ///
    /// # Safety
    /// `hw_frames` must point to an initialised `AVBufferRef` of an `AVHWFramesContext`.
    pub unsafe fn open_nvenc(
        settings: VideoSettings,
        format: ffmpeg::format::Pixel,
        hw_frames: *mut ffi::AVBufferRef,
    ) -> Result<Self> {
        let options = [("preset", "p4"), ("tune", "ll"), ("rc", "vbr"), ("forced-idr", "1"), ("no-scenecut", "1")];
        let name = match settings.codec {
            Codec::Hevc => "hevc_nvenc",
            Codec::Av1 => "av1_nvenc",
        };
        Self::open(name, settings, format, Some(hw_frames), &options)
    }

    /// A software encoder over frames of `format`, for tests and the e2e-only CPU build.
    pub fn open_software(name: &str, settings: VideoSettings, format: ffmpeg::format::Pixel) -> Result<Self> {
        // no extra keyframes at scene cuts: chunks are cut at the keyframes (x264 and x265 take their own option)
        let options = [("preset", "ultrafast"), ("sc_threshold", "0"), ("x265-params", "log-level=error:scenecut=0")];
        Self::open(name, settings, format, None, &options)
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
        let bitrate = bitrate(settings.width, settings.height, settings.quality, settings.codec);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_is_about_3_mbit_per_megapixel() {
        assert_eq!(bitrate(5120, 1440, Quality::Standard, Codec::Hevc), 22_118_400);
        assert_eq!(bitrate(1920, 1080, Quality::Standard, Codec::Hevc), 6_220_800);
    }

    #[test]
    fn low_and_high_are_half_and_one_and_a_half() {
        assert_eq!(bitrate(1920, 1080, Quality::Low, Codec::Hevc), 3_110_400);
        assert_eq!(bitrate(1920, 1080, Quality::High, Codec::Hevc), 9_331_200);
    }

    #[test]
    fn av1_takes_0_7_of_the_hevc_rate() {
        assert_eq!(bitrate(1920, 1080, Quality::Standard, Codec::Av1), 4_354_560);
    }

    #[test]
    fn a_tiny_window_has_a_floor_that_quality_still_scales() {
        assert_eq!(bitrate(320, 240, Quality::Standard, Codec::Hevc), 2_000_000);
        assert_eq!(bitrate(320, 240, Quality::Low, Codec::Hevc), 1_000_000);
    }

    #[test]
    fn av1_that_doesnt_open_falls_back_to_hevc_and_neither_is_no_nvenc() {
        let settings = VideoSettings { width: 2, height: 2, fps: 60, quality: Quality::Low, codec: Codec::Av1 };
        let opened = open_or_fall_back(settings, |s| match s.codec {
            Codec::Av1 => anyhow::bail!("not on this GPU"),
            codec => Ok((codec, s.quality)),
        });
        assert_eq!(opened.unwrap(), (Codec::Hevc, Quality::Low));
        let none = open_or_fall_back::<()>(settings, |_| anyhow::bail!("no sessions"));
        assert!(none.unwrap_err().downcast_ref::<NoNvenc>().is_some());
    }

    #[test]
    fn an_hour_is_the_video_and_five_tracks() {
        // 6.2208 Mbit/s of video and 5 x 128 kbit/s of sound for 3600 s
        assert!((gb_per_hour(6_220_800) - 3.087).abs() < 0.001);
    }

    #[test]
    fn a_few_frames_go_through_an_encoder_that_works() {
        let settings = VideoSettings::probe(Codec::Hevc);
        let mut encoder = VideoEncoder::open_software("libx264", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
        let blank = || Ok(ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, settings.width, settings.height));
        encode_a_few(&mut encoder, blank).unwrap();
    }

    #[test]
    fn a_frame_that_cant_be_made_fails_the_try() {
        let settings = VideoSettings::probe(Codec::Hevc);
        let mut encoder = VideoEncoder::open_software("libx264", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
        assert!(encode_a_few(&mut encoder, || anyhow::bail!("no free frame")).is_err());
    }
}
