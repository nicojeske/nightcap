//! The worker: one process per Game window (ADR 0003), a new Recording per size. It takes the window's
//! picture and the Tracks, and writes a Recording from the first frame that shows something until the main
//! process closes its standard input, or the window has been gone for two minutes. A new size of the window
//! ends it and starts the next in the same process. On
//! that input the main process also says which processes are the Game's, a line of pids each time they
//! change.

use std::collections::HashSet;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use time::OffsetDateTime;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::capture::WindowCapture;
use super::frames::Frames;
use super::tracks::Captures;
use super::{now_us, window};
use crate::audio::Mixer;
use crate::config::{AudioSettings, VideoPrefs, load_clean_mic};
use crate::encode::VideoSettings;
use crate::game_window::{Picture, Presence};
use crate::recording::muxer::Muxer;
use crate::recording::writer::{NewRecording, SAMPLE_RATE, Writer};
use crate::report::Report;

pub const FPS: u32 = 60;
/// How far the Tracks are written behind the video, for the captured audio to arrive.
const AUDIO_LAG: u64 = SAMPLE_RATE as u64 / 5;

/// What the main process hands a worker.
pub struct Job {
    pub root: PathBuf,
    pub appid: u32,
    pub game: String,
    /// The Game window's handle.
    pub hwnd: isize,
    /// The Game's processes, as they are now.
    pub pids: Vec<u32>,
}

/// Records the window until standard input closes or the window has been gone for too long.
pub fn run(job: Job) -> Result<()> {
    // SAFETY: once, on the thread that does the capturing
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let game = Arc::new(Mutex::new(job.pids.iter().copied().collect()));
    let stop = listen(game.clone())?;
    let capture = WindowCapture::start(job.hwnd)?;
    let audio = Captures::start(game, AudioSettings::load()?)?;
    let stopped = || stop.load(Ordering::Relaxed);
    // the window's first picture that shows something; later black ones are the Game's own
    let gone = || stopped() || !window::there(job.hwnd);
    Report::Waiting.send();
    if let Some(mut size) = first_size(&capture, &gone) {
        while let Some(resized) = record(&job, &capture, &audio, size, &stopped)? {
            size = resized;
        }
    }
    // a hang while the captures are torn down is watched too
    Report::Busy.send();
    Ok(())
}

/// Takes the Game's processes from standard input. The main process closes it to end the Recording (and so
/// does its death): then the returned flag is set.
fn listen(game: Arc<Mutex<HashSet<u32>>>) -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    thread::Builder::new()
        .name("stdin".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if let Ok(mut game) = game.lock() {
                    *game = line.split_whitespace().filter_map(|pid| pid.parse().ok()).collect();
                }
            }
            stopped.store(true, Ordering::Relaxed);
        })
        .context("watching for the stop")?;
    Ok(stop)
}

/// The size to record the window at, once it shows something; None if the recording is over instead.
/// Even, because the chroma has half the resolution.
fn size_of(capture: &WindowCapture) -> Option<(u32, u32)> {
    let latest = capture.latest();
    latest.texture.as_ref()?;
    Some((latest.width & !1, latest.height & !1)).filter(|&(w, h)| w > 0 && h > 0)
}

fn first_size(capture: &WindowCapture, ended: &impl Fn() -> bool) -> Option<(u32, u32)> {
    let mut black = false;
    while !ended() {
        if let Some(size) = size_of(capture) {
            // a picture that can't be judged is recorded
            let shows = capture.black().map(|black| !black).unwrap_or_else(|e| {
                log::warn!("can't tell whether the picture is black: {e:#}");
                true
            });
            if shows {
                return Some(size);
            }
            if !std::mem::replace(&mut black, true) {
                log::info!("the window is black so far");
                Report::Black.send();
            }
            thread::sleep(Duration::from_millis(100));
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
    None
}

/// One Recording of the window at `size`. Returns the window's new size, if that is why it ended.
fn record(
    job: &Job,
    capture: &WindowCapture,
    audio: &Captures,
    size: (u32, u32),
    stopped: &impl Fn() -> bool,
) -> Result<Option<(u32, u32)>> {
    Report::Busy.send();
    // read again for every Recording: a change applies from the next one
    let VideoPrefs { quality, codec } = VideoPrefs::load()?;
    let settings = VideoSettings { width: size.0, height: size.1, fps: FPS, quality, codec };
    let (mut frames_of, mut encoder) = Frames::open(capture, settings)?;
    let new = NewRecording {
        version: env!("CARGO_PKG_VERSION"),
        appid: job.appid,
        game: &job.game,
        fps: FPS,
        video: encoder.parameters(),
        bitrate: encoder.bitrate,
    };
    let writer = Writer::create(&job.root, new, OffsetDateTime::now_utc)?;
    log::info!("recording {} at {}x{} into {}", job.game, size.0, size.1, writer.folder().display());
    let folder = writer.folder().into();
    let muxer = Muxer::start(writer)?;
    Report::Recording { width: size.0, height: size.1, folder }.send();

    let start = now_us();
    let mut mixer = Mixer::new(load_clean_mic()?);
    let mut frames: u64 = 0;
    let mut written: u64 = 0;
    let mut presence = Presence::default();
    let mut resized = None;
    'recording: loop {
        if window::there(job.hwnd) {
            if presence.found() {
                log::info!("the Game window is back");
                Report::Found.send();
            }
        } else if presence.lost(Instant::now()) {
            log::info!("the Game window is gone: holding its last frame");
            Report::Lost.send();
        }
        let state = presence.at(Instant::now());
        if state == Picture::Over {
            log::info!("the Game window has been gone too long: the Recording ends");
            break;
        }
        let due = (now_us() - start) as u64 * u64::from(FPS) / 1_000_000;
        while state != Picture::Settling && frames <= due {
            let mut frame = frames_of.frame(capture, &capture.latest())?;
            frame.set_pts(Some(frames as i64));
            for packet in encoder.encode(&frame)? {
                if !muxer.video(packet) {
                    break 'recording;
                }
            }
            frames += 1;
        }
        let video = frames * u64::from(SAMPLE_RATE) / u64::from(FPS);
        write_tracks(&muxer, audio, &mut mixer, start, &mut written, video.saturating_sub(AUDIO_LAG));

        if stopped() {
            break;
        }
        // a minimized window keeps its size, whatever Windows says it is now
        if state == Picture::Shown && !window::minimized(job.hwnd) {
            resized = size_of(capture).filter(|&now| now != size);
            if resized.is_some() {
                break;
            }
        }
        let mut next = start + (frames * 1_000_000 / u64::from(FPS)) as i64;
        if state == Picture::Settling {
            next = now_us() + 1_000_000 / i64::from(FPS);
        }
        thread::sleep(Duration::from_micros((next - now_us()).max(0) as u64));
    }
    for packet in encoder.finish()? {
        muxer.video(packet);
    }
    // the last of the sound is still on its way
    thread::sleep(Duration::from_millis(100));
    let video = frames * u64::from(SAMPLE_RATE) / u64::from(FPS);
    write_tracks(&muxer, audio, &mut mixer, start, &mut written, video);
    // says why, if the writing failed along the way
    let folder = muxer.finish()?;
    log::info!("finished {} ({:.1} s)", folder.display(), frames as f64 / f64::from(FPS));
    Ok(resized)
}

/// Hands the muxer the Mix and the Tracks up to sample `until`, as captured.
fn write_tracks(muxer: &Muxer, audio: &Captures, mixer: &mut Mixer, start: i64, written: &mut u64, until: u64) {
    for piece in audio.pieces.try_iter() {
        mixer.push(piece.track, piece.source, piece.at_us - start, &piece.samples);
    }
    if until > *written {
        muxer.audio(mixer.take_until(until));
        *written = until;
    }
}
