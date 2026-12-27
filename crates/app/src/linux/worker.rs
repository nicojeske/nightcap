//! The worker: one process per Game run (ADR 0003). It takes the frames the Game's layer offers and what the
//! PC plays, and writes a Recording from the first frame until the Game is gone or it is told to stop. A new
//! size of the Game's window starts a new Recording. A window that is gone leaves its last frame standing for
//! up to two minutes.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use time::OffsetDateTime;

use super::audio_capture::Capture;
use super::gpu::{Gpu, Image};
use super::now_us;
use super::protocol::{self, Msg, Received};
use crate::audio::Mixer;
use crate::config::{AudioSettings, VideoPrefs};
use crate::encode::{self, DISK_FULL_EXIT, NO_NVENC_EXIT, NoNvenc, VideoEncoder, VideoSettings};
use crate::game_window::{Picture, Presence};
use crate::recording::muxer::Muxer;
use crate::recording::writer::{NewRecording, SAMPLE_RATE, Writer};
use crate::report::Report;

pub const FPS: u32 = 60;
/// How long a window that was said to present may take for its first frame.
const FIRST_FRAME_WITHIN: Duration = Duration::from_secs(10);
/// How far the Tracks are written behind the video, for the captured audio to arrive.
const AUDIO_LAG: u64 = SAMPLE_RATE as u64 / 5;

/// What the main process hands a worker.
pub struct Job {
    /// The layer's connection, after its hello.
    pub socket: OwnedFd,
    pub root: PathBuf,
    pub appid: u32,
    pub game: String,
    /// The GPU the Game renders on.
    pub gpu: [u8; 16],
    /// The Game's reaper: its descendants are the Game's processes.
    pub reaper: u32,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// Makes SIGTERM and SIGINT end the Recording cleanly.
pub fn stop_on_signals() {
    // SAFETY: the handler only stores a flag
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
    }
}

pub fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// A shared image the layer announced.
struct Texture {
    msg: Msg,
    fd: OwnedFd,
}

/// Why a Recording ended.
enum End {
    Gone,
    Stopped,
    /// Writing the Recording failed.
    Failed,
    /// The Game's window has another size now.
    Resized(Texture),
}

/// Records until the Game's layer disconnects or a signal says stop, then leaves the process: the NVIDIA
/// driver deadlocks in the default teardown, so this never returns.
pub fn run(job: Job) -> ! {
    stop_on_signals();
    let code = match record_game(&job) {
        Ok(()) => 0,
        Err(e) => {
            log::error!("recording {} failed: {e:#}", job.game);
            if e.downcast_ref::<NoNvenc>().is_some() {
                i32::from(NO_NVENC_EXIT)
            } else if encode::disk_full(&e) {
                i32::from(DISK_FULL_EXIT)
            } else {
                1
            }
        }
    };
    // SAFETY: everything worth flushing is written; see above
    unsafe { libc::_exit(code) }
}

fn record_game(job: &Job) -> Result<()> {
    let gpu = Gpu::new(&job.gpu).context(NoNvenc)?;
    let settings = AudioSettings::load()?;
    let audio = Capture::start(job.reaper, settings).context("capturing the audio")?;
    let socket = job.socket.as_raw_fd();
    let mut texture: Option<Texture> = None;
    Report::Waiting.send();
    // a layer that is gone by now leaves nothing to record
    let mut first_frame_by = Instant::now() + FIRST_FRAME_WITHIN;
    let mut alive = request(socket).is_ok();
    while alive && !stopping() && Instant::now() < first_frame_by {
        let Ok(message) = receive(socket, 100_000) else { break };
        match message {
            Some((msg, fd)) if msg.kind == protocol::TEXTURE => {
                texture = Some(Texture { msg, fd: fd.context("an image without its dmabuf")? });
            }
            Some((msg, sync)) if msg.kind == protocol::FRAME => {
                let Some(current) = texture.take() else { bail!("a frame before its image") };
                let mut image = gpu.import(&current.msg, current.fd.as_raw_fd())?;
                wait_for(sync)?;
                image.take();
                match record(job, socket, &audio, &mut image, &current.msg)? {
                    End::Gone | End::Stopped | End::Failed => break,
                    End::Resized(next) => {
                        log::info!("the window is {}x{} now: a new Recording", next.msg.width, next.msg.height);
                        texture = Some(next);
                        Report::Waiting.send();
                        first_frame_by = Instant::now() + FIRST_FRAME_WITHIN;
                        alive = request(socket).is_ok();
                    }
                }
            }
            Some(_) => {}
            None => {}
        }
    }
    // a hang in the driver's teardown is watched too
    Report::Busy.send();
    drop(audio);
    gpu.close();
    Ok(())
}

/// One Recording, from the frame `image` holds.
fn record(job: &Job, socket: RawFd, audio: &Capture, image: &mut Image<'_>, shape: &Msg) -> Result<End> {
    Report::Busy.send();
    // read again for every Recording: a change applies from the next one
    let VideoPrefs { quality, codec } = VideoPrefs::load()?;
    let settings = VideoSettings { width: image.width, height: image.height, fps: FPS, quality, codec };
    let mut encoder = encode::open_or_fall_back(settings, |settings| {
        // SAFETY: the image's frames context is initialised and outlives the encoder
        unsafe { VideoEncoder::open_nvenc(settings, ffmpeg_next::format::Pixel::CUDA, image.frames_context()) }
    })?;
    let new = NewRecording {
        version: env!("CARGO_PKG_VERSION"),
        appid: job.appid,
        game: &job.game,
        fps: FPS,
        video: encoder.parameters(),
        bitrate: encoder.bitrate,
    };
    let writer = Writer::create(&job.root, new, OffsetDateTime::now_utc)?;
    log::info!("recording {} at {}x{} into {}", job.game, image.width, image.height, writer.folder().display());
    let folder = writer.folder().into();
    let muxer = Muxer::start(writer)?;

    Report::Recording { width: image.width, height: image.height, folder }.send();

    // Opening the encoder took a while: the Recording starts with what the Game shows now, not with a frame
    // that would have to stand still until the first tick catches up
    fresh_frame(socket, image);
    let start = now_us();
    let mut mixer = Mixer::new();
    let mut frames: u64 = 0;
    let mut written: u64 = 0;
    let mut asked = false;
    let mut presence = Presence::default();
    let mut connected = true;
    let lost = |presence: &mut Presence| {
        if presence.lost(Instant::now()) {
            log::info!("the Game window is gone: holding its last frame");
            Report::Lost.send();
        }
    };
    let found = |presence: &mut Presence| {
        if presence.found() {
            log::info!("the Game window is back");
            Report::Found.send();
        }
    };
    let end = 'recording: loop {
        let state = presence.at(Instant::now());
        if state == Picture::Over {
            log::info!("the Game window has been gone too long: the Recording ends");
            break End::Gone;
        }
        let due = (now_us() - start) as u64 * u64::from(FPS) / 1_000_000;
        while state != Picture::Settling && frames <= due {
            let mut frame = image.frame()?;
            frame.set_pts(Some(frames as i64));
            for packet in encoder.encode(&frame)? {
                if !muxer.video(packet) {
                    break 'recording End::Failed;
                }
            }
            frames += 1;
        }
        // one frame is asked for per frame encoded, so the game copies no more than is recorded
        if connected && !asked {
            match request(socket) {
                Ok(()) => asked = true,
                Err(_) => {
                    connected = false;
                    lost(&mut presence);
                }
            }
        }
        let video = frames * u64::from(SAMPLE_RATE) / u64::from(FPS);
        if !write_tracks(&muxer, audio, &mut mixer, start, &mut written, video.saturating_sub(AUDIO_LAG)) {
            break End::Failed;
        }

        let mut next = start + (frames * 1_000_000 / u64::from(FPS)) as i64;
        if state == Picture::Settling {
            next = now_us() + 1_000_000 / i64::from(FPS);
        }
        loop {
            if stopping() {
                break 'recording End::Stopped;
            }
            let wait = next - now_us();
            if wait <= 0 {
                break;
            }
            if !connected {
                thread::sleep(Duration::from_micros(wait as u64));
                continue;
            }
            let Ok(message) = receive(socket, wait) else {
                connected = false;
                lost(&mut presence);
                continue;
            };
            match message {
                Some((msg, sync)) if msg.kind == protocol::FRAME => {
                    wait_for(sync)?;
                    image.take();
                    asked = false;
                    found(&mut presence);
                    // the next one is asked for after the next tick
                    thread::sleep(Duration::from_micros((next - now_us()).max(0) as u64));
                }
                Some((msg, fd)) if msg.kind == protocol::TEXTURE => {
                    let fd = fd.context("an image without its dmabuf")?;
                    if (msg.width, msg.height) != (shape.width, shape.height) {
                        break 'recording End::Resized(Texture { msg, fd });
                    }
                    // the same window again (a new swapchain): the last frame stays until the next one
                    log::info!("the game made its swapchain anew");
                    image.replace(&msg, fd.as_raw_fd())?;
                    found(&mut presence);
                }
                Some((msg, _)) if msg.kind == protocol::SHOWING && msg.width == 0 => lost(&mut presence),
                _ => {}
            }
        }
    };
    for packet in encoder.finish()? {
        muxer.video(packet);
    }
    // the last of the sound is still on its way from PipeWire
    thread::sleep(Duration::from_millis(100));
    let video = frames * u64::from(SAMPLE_RATE) / u64::from(FPS);
    write_tracks(&muxer, audio, &mut mixer, start, &mut written, video);
    // says why, if the writing failed
    let folder = muxer.finish()?;
    log::info!("finished {} ({:.1} s)", folder.display(), frames as f64 / f64::from(FPS));
    Ok(end)
}

/// Takes the Game's next frame, if it comes within a second (a paused or minimised Game may not present).
/// A Game that is gone or an image that can't be read shows up in the Recording's own loop.
fn fresh_frame(socket: RawFd, image: &mut Image<'_>) {
    if request(socket).is_err() {
        return;
    }
    let deadline = now_us() + 1_000_000;
    while now_us() < deadline && !stopping() {
        match receive(socket, deadline - now_us()) {
            Ok(Some((msg, sync))) if msg.kind == protocol::FRAME => {
                if wait_for(sync).is_ok() {
                    image.take();
                }
                return;
            }
            Ok(Some((msg, Some(fd)))) if msg.kind == protocol::TEXTURE => {
                if let Err(e) = image.replace(&msg, fd.as_raw_fd()) {
                    log::warn!("can't read the Game's new image: {e:#}");
                }
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

/// Writes the Mix and the Tracks up to sample `until`; false once the writing failed.
fn write_tracks(muxer: &Muxer, audio: &Capture, mixer: &mut Mixer, start: i64, written: &mut u64, until: u64) -> bool {
    for piece in audio.pieces.try_iter() {
        // one source per Track: the graph has already added up what plays into a tap
        mixer.push(piece.track, 0, piece.at_us - start, &piece.samples);
    }
    if until <= *written {
        return true;
    }
    *written = until;
    muxer.audio(mixer.take_until(until))
}

fn request(socket: RawFd) -> Result<()> {
    if !protocol::send(socket, &Msg::new(protocol::REQUEST), None) {
        bail!("the game's layer is gone");
    }
    Ok(())
}

/// The layer's next message, if one comes within `timeout_us`. An error: the Game is gone.
fn receive(socket: RawFd, timeout_us: i64) -> Result<Option<(Msg, Option<OwnedFd>)>> {
    if !readable(socket, timeout_us) {
        return Ok(None);
    }
    match protocol::recv(socket, libc::MSG_DONTWAIT) {
        Received::Nothing => Ok(None),
        // SAFETY: the fd is ours since it arrived
        Received::Message(msg, fd) => Ok(Some((msg, fd.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })))),
        Received::Closed => bail!("the game's layer disconnected"),
    }
}

fn readable(fd: RawFd, timeout_us: i64) -> bool {
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let timeout = libc::timespec { tv_sec: timeout_us / 1_000_000, tv_nsec: timeout_us % 1_000_000 * 1000 };
    // SAFETY: one pollfd
    unsafe { libc::ppoll(&mut poll, 1, &timeout, std::ptr::null()) > 0 }
}

/// Waits until the copy the sync fd stands for is done.
fn wait_for(sync: Option<OwnedFd>) -> Result<()> {
    if let Some(sync) = sync
        && !readable(sync.as_raw_fd(), 1_000_000)
        && !stopping()
    {
        bail!("the game's frame never finished");
    }
    Ok(())
}
