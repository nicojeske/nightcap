//! The DASH writer: takes a Recording's encoded video packets and its five Tracks as PCM, and writes the
//! folder `docs/format.md` describes, with FFmpeg's `dash` muxer for the chunks and Nightcap's own
//! `session.mpd`. Platform-neutral.

use std::path::{Path, PathBuf};
use std::{fs, thread, time::Duration};

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;
use time::OffsetDateTime;

use super::codecs::video_codecs;
use super::info::{Info, folder_name};
use super::mpd::{CHUNK_MS, Manifest, TRACK_BITRATE, VideoRepresentation};

pub const SAMPLE_RATE: u32 = 48_000;
/// The Tracks of a Recording, in stream order: stream 1 is Track 0.
pub const TRACKS: usize = 5;
/// The muxer's own manifest, which nobody reads.
const MUXER_MPD: &str = ".muxer.mpd";
/// A chunk's length in samples of a Track.
const CHUNK_SAMPLES: i64 = (CHUNK_MS * SAMPLE_RATE as u64 / 1000) as i64;

/// What a Recording starts from.
pub struct NewRecording<'a> {
    pub version: &'a str,
    pub appid: u32,
    pub game: &'a str,
    pub fps: u32,
    /// The video encoder's parameters.
    pub video: ffmpeg::codec::Parameters,
    /// The video's target bit rate.
    pub bitrate: u64,
}

struct Track {
    encoder: ffmpeg::encoder::Audio,
    /// Interleaved stereo not yet encoded.
    pending: Vec<f32>,
    /// Samples given to the encoder.
    sent: u64,
}

pub struct Writer {
    folder: PathBuf,
    output: ffmpeg::format::context::Output,
    tracks: Vec<Track>,
    fps: u32,
    width: u32,
    height: u32,
    bitrate: u64,
    frames: u64,
    /// The chunks each stream has under their names.
    taken: [u32; TRACKS + 1],
    /// Chunks every stream has finished.
    chunks: u32,
    /// The first chunk still on disk (the Buffer trims from the oldest end).
    first: u32,
    codecs: Option<String>,
}

impl Writer {
    /// Makes the Recording's folder, named by `now()` (the first frame's time), and writes `nightcap.json`.
    /// If another Recording has that second, waits for the next: a folder never gets a suffix.
    pub fn create(root: &Path, new: NewRecording, mut now: impl FnMut() -> OffsetDateTime) -> Result<Writer> {
        ffmpeg::init()?;
        let videos = root.join("video");
        // never the root itself: a root that isn't there (its disk unplugged) gets no footage
        match fs::create_dir(&videos) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(e).with_context(|| format!("creating {}", videos.display()));
            }
            _ => {}
        }
        let (folder, start) = loop {
            let start = now();
            let folder = videos.join(folder_name(new.appid, start));
            match fs::create_dir(&folder) {
                Ok(()) => break (folder, start),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(e).with_context(|| format!("creating {}", folder.display())),
            }
        };
        let info = Info::new(new.version, new.appid, new.game, start, new.bitrate);
        write_atomically(&folder.join("nightcap.json"), info.to_json())?;

        let mut output = ffmpeg::format::output_as(&muxer_path(&folder), "dash")?;
        // SAFETY: the parameters are owned by `new`
        let (width, height) = unsafe { ((*new.video.as_ptr()).width as u32, (*new.video.as_ptr()).height as u32) };
        {
            let hevc = new.video.id() == ffmpeg::codec::Id::HEVC;
            let mut stream = output.add_stream(ffmpeg::encoder::find(new.video.id()))?;
            stream.set_parameters(new.video);
            stream.set_time_base((1, new.fps as i32));
            // SAFETY: the stream was just added; `hev1`, never `hvc1` (docs/format.md)
            unsafe {
                (*(*stream.as_mut_ptr()).codecpar).codec_tag = if hevc { u32::from_le_bytes(*b"hev1") } else { 0 };
            }
        }
        let mut tracks = Vec::with_capacity(TRACKS);
        for _ in 0..TRACKS {
            let encoder = open_aac()?;
            let mut stream = output.add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::AAC))?;
            stream.set_parameters(ffmpeg::codec::Parameters::from(&encoder));
            stream.set_time_base((1, SAMPLE_RATE as i32));
            tracks.push(Track { encoder, pending: vec![], sent: 0 });
        }
        let sets: Vec<_> = (0..=TRACKS).map(|k| format!("id={k},streams={k}")).collect();
        // Without a window the muxer keeps an entry per chunk and stream for as long as the Recording runs. With
        // one it also deletes the files of the chunks that leave it, which is the Buffer's job: so it writes them
        // under names of its own, and `take_chunks` moves each to the chunk's name long before the muxer, eight
        // chunks on, deletes what is left under its own.
        let options: ffmpeg::Dictionary = [
            ("seg_duration", "3"),
            ("use_template", "1"),
            ("use_timeline", "0"),
            ("init_seg_name", "init-stream$RepresentationID$.m4s"),
            ("media_seg_name", ".muxed-stream$RepresentationID$-$Number%05d$.m4s"),
            ("window_size", "1"),
            ("extra_window_size", "7"),
            ("adaptation_sets", &sets.join(" ")),
        ]
        .into_iter()
        .collect();
        output.write_header_with(options).context("starting the dash muxer")?;
        Ok(Writer {
            folder,
            output,
            tracks,
            fps: new.fps,
            width,
            height,
            bitrate: new.bitrate,
            frames: 0,
            taken: [0; TRACKS + 1],
            chunks: 0,
            first: 1,
            codecs: None,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The next video frame's packet, pts in `1/fps` counting from 0.
    pub fn write_video(&mut self, mut packet: ffmpeg::Packet) -> Result<()> {
        packet.set_stream(0);
        packet.set_duration(1);
        let tb = self.output.stream(0).context("no video stream")?.time_base();
        packet.rescale_ts((1, self.fps as i32), tb);
        packet.write_interleaved(&mut self.output)?;
        self.frames += 1;
        for k in 0..TRACKS {
            self.encode_audio(k)?;
        }
        self.publish()
    }

    /// The next samples of every Track (0: the Mix, stream 1), interleaved stereo, from the Recording's
    /// start: the muxer holds chunks back until every stream has something, so a silent Track still gets its
    /// silence. Audio past the video's end is held back, and cut at the end.
    pub fn write_audio(&mut self, tracks: [&[f32]; TRACKS]) -> Result<()> {
        for (k, samples) in tracks.into_iter().enumerate() {
            self.tracks[k].pending.extend_from_slice(samples);
            self.encode_audio(k)?;
        }
        Ok(())
    }

    /// The samples the video so far covers.
    fn video_samples(&self) -> u64 {
        self.frames * u64::from(SAMPLE_RATE) / u64::from(self.fps)
    }

    /// The sample at which the Tracks end: the video's end, but late enough that a packet starts in the video's
    /// last chunk, so every stream has the same chunk numbers.
    fn audio_end(&self) -> u64 {
        let video = self.video_samples();
        let chunk = CHUNK_MS * u64::from(SAMPLE_RATE) / 1000;
        let Some(last) = video.checked_sub(1).map(|v| v / chunk * chunk) else { return 0 };
        let size = self.tracks.first().map_or(1024, |t| u64::from(t.encoder.frame_size()));
        video.max(last.next_multiple_of(size) + 1)
    }

    fn encode_audio(&mut self, k: usize) -> Result<()> {
        let limit = self.video_samples();
        loop {
            let track = &mut self.tracks[k];
            let size = track.encoder.frame_size() as usize;
            if track.pending.len() < size * 2 || track.sent + size as u64 > limit {
                return Ok(());
            }
            let frame = audio_frame(&track.pending[..size * 2], size, track.sent);
            track.pending.drain(..size * 2);
            track.sent += size as u64;
            track.encoder.send_frame(&frame)?;
            self.write_packets(k, limit)?;
        }
    }

    /// The packets Track `k`'s encoder has, except the encoder's priming (before sample 0: the muxer counts a
    /// stream's chunks from its first packet, so chunks would not line up with the video's) and those that
    /// start at or after sample `limit`.
    fn write_packets(&mut self, k: usize, limit: u64) -> Result<()> {
        let tb = self.output.stream(k + 1).context("no audio stream")?.time_base();
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.tracks[k].encoder.receive_packet(&mut packet) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            if packet.pts().is_some_and(|pts| pts < 0 || pts >= limit as i64) {
                continue;
            }
            // one call can bring many chunks' worth of sound: take them as they come
            let starts_a_chunk = packet.pts().is_some_and(|pts| pts % CHUNK_SAMPLES < 1024);
            packet.set_stream(k + 1);
            packet.rescale_ts((1, SAMPLE_RATE as i32), tb);
            packet.write_interleaved(&mut self.output)?;
            if starts_a_chunk {
                self.take_chunks()?;
            }
        }
    }

    /// Moves the chunks the muxer finished to their names, leaving an empty file for the muxer to delete.
    fn take_chunks(&mut self) -> Result<()> {
        for (k, taken) in self.taken.iter_mut().enumerate() {
            loop {
                let n = *taken + 1;
                let muxed = self.folder.join(format!(".muxed-stream{k}-{n:05}.m4s"));
                if !muxed.exists() {
                    break;
                }
                let chunk = self.folder.join(format!("chunk-stream{k}-{n:05}.m4s"));
                fs::rename(&muxed, &chunk).with_context(|| format!("writing {}", chunk.display()))?;
                // without it the muxer only logs that it found nothing to delete
                let _ = fs::File::create(&muxed);
                *taken = n;
            }
        }
        Ok(())
    }

    /// Rewrites `session.mpd` when every stream has finished another chunk.
    fn publish(&mut self) -> Result<()> {
        self.take_chunks()?;
        let done = self.taken.into_iter().min().unwrap_or(0);
        if done > self.chunks {
            self.chunks = done;
            self.write_manifest(u64::from(self.chunks) * CHUNK_MS)?;
        }
        Ok(())
    }

    fn write_manifest(&mut self, duration_ms: u64) -> Result<()> {
        if self.codecs.is_none() {
            let init = fs::read(self.folder.join("init-stream0.m4s")).context("reading the video's init segment")?;
            self.codecs = Some(video_codecs(&init).context("the video's init segment names no codec")?);
        }
        // the Buffer may have trimmed the oldest chunks
        while self.first < self.chunks && !self.folder.join(format!("chunk-stream0-{:05}.m4s", self.first)).exists() {
            self.first += 1;
        }
        let manifest = Manifest {
            start_number: self.first,
            duration_ms: duration_ms - u64::from(self.first - 1) * CHUNK_MS,
            video: VideoRepresentation {
                codecs: self.codecs.clone().unwrap_or_default(),
                bandwidth: self.bitrate,
                width: self.width,
                height: self.height,
            },
        };
        write_atomically(&self.folder.join("session.mpd"), manifest.render())
    }

    /// Ends the Recording: the last chunk of every stream and the final `session.mpd`.
    pub fn finish(mut self) -> Result<PathBuf> {
        let end = self.audio_end();
        for k in 0..TRACKS {
            let track = &mut self.tracks[k];
            let size = track.encoder.frame_size() as usize;
            // silence where the capture stopped short of the video
            track.pending.resize((end - track.sent.min(end)) as usize * 2, 0.0);
            while !self.tracks[k].pending.is_empty() {
                let track = &mut self.tracks[k];
                track.pending.resize(track.pending.len().max(size * 2), 0.0);
                let frame = audio_frame(&track.pending[..size * 2], size, track.sent);
                track.pending.drain(..size * 2);
                track.sent += size as u64;
                track.encoder.send_frame(&frame)?;
                self.write_packets(k, end)?;
            }
            self.tracks[k].encoder.send_eof()?;
            self.write_packets(k, end)?;
        }
        self.output.write_trailer()?;
        self.take_chunks()?;
        if self.frames > 0 {
            self.write_manifest(self.frames * 1000 / u64::from(self.fps))?;
        }
        // FFmpeg holds the muxer's own manifest open, and Windows removes no open file
        drop(self.output);
        for entry in fs::read_dir(&self.folder)?.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name.ends_with(".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(self.folder)
    }
}

/// The dash muxer finds the folder for its segments by the last `/` only, also on Windows.
fn muxer_path(folder: &Path) -> PathBuf {
    let path = folder.join(MUXER_MPD);
    if cfg!(windows) { path.to_string_lossy().replace('\\', "/").into() } else { path }
}

/// Writes `text` to `path` through `<path>.tmp` and a rename, so no reader sees half a file.
pub fn write_atomically(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, contents).with_context(|| format!("writing {}", path.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

fn open_aac() -> Result<ffmpeg::encoder::Audio> {
    let codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC).context("FFmpeg has no AAC encoder")?;
    let mut audio = ffmpeg::codec::context::Context::new_with_codec(codec).encoder().audio()?;
    audio.set_rate(SAMPLE_RATE as i32);
    audio.set_format(ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar));
    audio.set_channel_layout(ffmpeg::ChannelLayout::STEREO);
    audio.set_bit_rate(TRACK_BITRATE as usize);
    audio.set_time_base((1, SAMPLE_RATE as i32));
    // SAFETY: the context is ours and not yet open
    unsafe { (*audio.as_mut_ptr()).flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32 };
    Ok(audio.open_as(codec)?)
}

fn audio_frame(interleaved: &[f32], samples: usize, pts: u64) -> ffmpeg::frame::Audio {
    let format = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar);
    let mut frame = ffmpeg::frame::Audio::new(format, samples, ffmpeg::ChannelLayout::STEREO);
    frame.set_rate(SAMPLE_RATE);
    frame.set_pts(Some(pts as i64));
    for channel in 0..2 {
        let plane = frame.plane_mut::<f32>(channel);
        for (out, pair) in plane.iter_mut().zip(interleaved.as_chunks::<2>().0) {
            *out = pair[channel];
        }
    }
    frame
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::encode::{VideoEncoder, VideoSettings};
    use time::macros::datetime;

    const FPS: u32 = 60;

    /// Encodes `seconds` of flat frames with libx265 (no GPU needed) and a tone on the Mix, through the writer.
    /// Returns the folder; `during` sees the folder after `look_at` seconds were written.
    pub(crate) fn record(root: &Path, seconds: f64, look_at: f64, during: impl FnOnce(&Path)) -> PathBuf {
        let settings =
            VideoSettings { width: 320, height: 240, fps: FPS, quality: Default::default(), codec: Default::default() };
        let mut enc = VideoEncoder::open_software("libx265", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
        let mut w = Writer::create(
            root,
            NewRecording {
                version: "0.1.0",
                appid: 4_000_001,
                game: "Nightcap Fake Game",
                fps: FPS,
                video: enc.parameters(),
                bitrate: 2_000_000,
            },
            || datetime!(2026-12-27 19:30:05.120 UTC),
        )
        .unwrap();
        let frames = (seconds * f64::from(FPS)).round() as u64;
        let mut during = Some(during);
        for n in 0..frames {
            let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 320, 240);
            for p in 0..3 {
                frame.data_mut(p).fill(128);
            }
            frame.set_pts(Some(n as i64));
            for packet in enc.encode(&frame).unwrap() {
                w.write_video(packet).unwrap();
            }
            // a tone, a little ahead of the video, as the capture delivers it
            let tone: Vec<f32> = (0..800)
                .flat_map(|i| {
                    let v = ((n * 800 + i) as f32 * 0.1).sin() * 0.3;
                    [v, v]
                })
                .collect();
            let silence = vec![0.0; tone.len()];
            w.write_audio([&tone, &silence, &silence, &silence, &silence]).unwrap();
            if (n as f64) >= look_at * f64::from(FPS)
                && let Some(f) = during.take()
            {
                f(w.folder());
            }
        }
        for packet in enc.finish().unwrap() {
            w.write_video(packet).unwrap();
        }
        w.finish().unwrap()
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    #[test]
    fn writes_the_folder_docs_format_md_describes() {
        let dir = tempfile::tempdir().unwrap();
        let folder = record(dir.path(), 6.5, 3.5, |running| {
            let mpd = std::fs::read_to_string(running.join("session.mpd")).unwrap();
            assert!(mpd.contains("mediaPresentationDuration=\"PT3.0S\""), "{mpd}");
            assert!(running.join("nightcap.json").exists());
        });
        assert_eq!(folder, dir.path().join("video/bg_4000001_20261227_193005"));
        let mut expected = vec!["nightcap.json".to_string(), "session.mpd".to_string()];
        for k in 0..6 {
            expected.push(format!("init-stream{k}.m4s"));
            for n in 1..=3 {
                expected.push(format!("chunk-stream{k}-{n:05}.m4s"));
            }
        }
        expected.sort();
        assert_eq!(files(&folder), expected);

        let mpd = std::fs::read_to_string(folder.join("session.mpd")).unwrap();
        assert!(mpd.contains("mediaPresentationDuration=\"PT6.5S\""), "{mpd}");
        assert!(mpd.contains("codecs=\"hev1."), "{mpd}");
        assert!(mpd.contains("width=\"320\" height=\"240\""), "{mpd}");

        // every stream is as long as the video
        for k in 0..6 {
            let secs = stream_seconds(&folder, k);
            assert!((secs - 6.5).abs() < 0.05, "stream {k} is {secs} s");
        }
    }

    #[test]
    fn a_recording_ending_on_a_chunk_boundary_has_no_extra_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let folder = record(dir.path(), 6.0, 0.0, |_| {});
        for k in 0..6 {
            assert!(folder.join(format!("chunk-stream{k}-00002.m4s")).exists(), "stream {k}");
            assert!(!folder.join(format!("chunk-stream{k}-00003.m4s")).exists(), "stream {k}");
        }
    }

    #[test]
    fn every_stream_ends_on_the_videos_chunk_number() {
        // 15 s and one frame: the video has a sixth chunk, but no AAC frame starts within those 800 samples
        let dir = tempfile::tempdir().unwrap();
        let folder = record(dir.path(), 901.0 / 60.0, 0.0, |_| {});
        for k in 0..6 {
            assert!(folder.join(format!("chunk-stream{k}-00006.m4s")).exists(), "stream {k}");
            assert!(!folder.join(format!("chunk-stream{k}-00007.m4s")).exists(), "stream {k}");
        }
    }

    #[test]
    fn the_manifest_starts_at_the_first_chunk_the_buffer_left() {
        let dir = tempfile::tempdir().unwrap();
        let folder = record(dir.path(), 8.0, 6.1, |running| {
            for k in 0..6 {
                std::fs::remove_file(running.join(format!("chunk-stream{k}-00001.m4s"))).unwrap();
            }
        });
        let mpd = std::fs::read_to_string(folder.join("session.mpd")).unwrap();
        assert!(mpd.contains("startNumber=\"2\""), "{mpd}");
        assert!(mpd.contains("<Period id=\"0\" start=\"PT3.0S\">"), "{mpd}");
        assert!(mpd.contains("mediaPresentationDuration=\"PT5.0S\""), "{mpd}");
    }

    #[test]
    fn sound_that_arrives_all_at_once_loses_no_chunk() {
        // 42 s of video, then its sound in one piece: 14 chunks a Track, more than the muxer remembers
        let dir = tempfile::tempdir().unwrap();
        let settings =
            VideoSettings { width: 320, height: 240, fps: FPS, quality: Default::default(), codec: Default::default() };
        let mut enc = VideoEncoder::open_software("libx265", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
        let new = NewRecording {
            version: "0.1.0",
            appid: 4_000_001,
            game: "G",
            fps: FPS,
            video: enc.parameters(),
            bitrate: 1,
        };
        let mut w = Writer::create(dir.path(), new, || datetime!(2026-12-27 19:30:05 UTC)).unwrap();
        for n in 0..42 * u64::from(FPS) {
            let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 320, 240);
            for p in 0..3 {
                frame.data_mut(p).fill(128);
            }
            frame.set_pts(Some(n as i64));
            for packet in enc.encode(&frame).unwrap() {
                w.write_video(packet).unwrap();
            }
        }
        for packet in enc.finish().unwrap() {
            w.write_video(packet).unwrap();
        }
        let silence = vec![0.0; 42 * SAMPLE_RATE as usize * 2];
        w.write_audio([silence.as_slice(); TRACKS]).unwrap();
        let folder = w.finish().unwrap();
        for k in 0..6 {
            for n in 1..=14 {
                let chunk = folder.join(format!("chunk-stream{k}-{n:05}.m4s"));
                assert!(std::fs::metadata(&chunk).is_ok_and(|m| m.len() > 0), "{}", chunk.display());
            }
        }
        assert!(files(&folder).iter().all(|f| !f.starts_with('.')), "{:?}", files(&folder));
    }

    #[test]
    fn two_recordings_of_one_second_wait_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("video/bg_4000001_20261227_193005")).unwrap();
        let mut times = vec![datetime!(2026-12-27 19:30:06.001 UTC), datetime!(2026-12-27 19:30:05.900 UTC)];
        let settings =
            VideoSettings { width: 320, height: 240, fps: FPS, quality: Default::default(), codec: Default::default() };
        let enc = VideoEncoder::open_software("libx265", settings, ffmpeg::format::Pixel::YUV420P).unwrap();
        let w = Writer::create(
            dir.path(),
            NewRecording {
                version: "0.1.0",
                appid: 4_000_001,
                game: "G",
                fps: FPS,
                video: enc.parameters(),
                bitrate: 1,
            },
            move || times.pop().unwrap(),
        )
        .unwrap();
        assert!(w.folder().ends_with("bg_4000001_20261227_193006"));
    }

    /// The length of stream `k` as a player sees it: its init segment plus its chunks.
    fn stream_seconds(folder: &Path, k: usize) -> f64 {
        let mut data = std::fs::read(folder.join(format!("init-stream{k}.m4s"))).unwrap();
        for n in 1.. {
            match std::fs::read(folder.join(format!("chunk-stream{k}-{n:05}.m4s"))) {
                Ok(c) => data.extend(c),
                Err(_) => break,
            }
        }
        let whole = folder.parent().unwrap().join(format!("s{k}.mp4"));
        std::fs::write(&whole, data).unwrap();
        let input = ffmpeg::format::input(&whole).unwrap();
        input.duration() as f64 / f64::from(ffmpeg::ffi::AV_TIME_BASE)
    }
}
