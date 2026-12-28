//! The writer's memory must not grow with the Recording's length. A test binary of its own, so that the
//! allocator's count is the writer's alone.
#![cfg(target_os = "linux")]

use ffmpeg_next as ffmpeg;
use nightcap::encode::{VideoEncoder, VideoSettings};
use nightcap::recording::writer::{NewRecording, TRACKS, Writer};
use time::macros::datetime;

const FPS: u32 = 60;
const FRAMES_PER_CHUNK: u64 = 180;
/// 3 s each: 15 minutes of Recording, after 5 for the allocations that happen once.
const CHUNKS: u64 = 300;
const WARM_UP: u64 = 100;

/// Bytes allocated and not freed, by everything in the process.
fn live_bytes() -> i64 {
    // SAFETY: takes no arguments and only reads the allocator's counters
    let info = unsafe { libc::mallinfo2() };
    (info.uordblks + info.hblkhd) as i64
}

#[test]
fn memory_does_not_grow_with_the_recording() {
    // FFmpeg would log every chunk it opens
    ffmpeg::log::set_level(ffmpeg::log::Level::Warning);
    let dir = tempfile::tempdir().unwrap();
    let settings =
        VideoSettings { width: 320, height: 240, fps: FPS, quality: Default::default(), codec: Default::default() };
    let mut encoder = VideoEncoder::open_software("libx265", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
    // one chunk's worth of video, written again and again
    let mut gop = vec![];
    for n in 0..FRAMES_PER_CHUNK {
        let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 320, 240);
        for p in 0..3 {
            frame.data_mut(p).fill(128);
        }
        frame.set_pts(Some(n as i64));
        gop.extend(encoder.encode(&frame).unwrap());
    }
    gop.extend(encoder.finish().unwrap());
    let new = NewRecording { version: "0.1.0", appid: 1, game: "G", fps: FPS, video: encoder.parameters(), bitrate: 1 };
    let mut writer = Writer::create(dir.path(), new, || datetime!(2026-12-27 19:30:05 UTC)).unwrap();
    let silence = vec![0.0; 800 * 2];
    let mut warm = 0;
    for chunk in 0..CHUNKS {
        for packet in &gop {
            let mut packet = packet.clone();
            let shift = (chunk * FRAMES_PER_CHUNK) as i64;
            packet.set_pts(packet.pts().map(|t| t + shift));
            packet.set_dts(packet.dts().map(|t| t + shift));
            writer.write_video(packet).unwrap();
            writer.write_audio([silence.as_slice(); TRACKS]).unwrap();
        }
        // the Buffer keeps a minute
        if chunk >= 20 {
            for k in 0..=TRACKS {
                let _ = std::fs::remove_file(writer.folder().join(format!("chunk-stream{k}-{:05}.m4s", chunk - 19)));
            }
        }
        if chunk == WARM_UP {
            warm = live_bytes();
        }
    }
    let per_hour = (live_bytes() - warm) * 1200 / (CHUNKS - 1 - WARM_UP) as i64;
    writer.finish().unwrap();
    // the muxer's own list of chunks would be 7 MB an hour
    assert!(per_hour < 1 << 20, "the writer keeps {} kB more per hour of Recording", per_hour / 1024);
}
