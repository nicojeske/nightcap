//! The worker: one process per Game run (ADR 0003). It takes the frames the Game's layer offers and what the
//! PC plays, and writes a Recording from the first frame until the Game is gone or it is told to stop. A new
//! size of the Game's window starts a new Recording.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use time::OffsetDateTime;

use super::audio_capture::Capture;
use super::gpu::{Gpu, Image};
use super::now_us;
use super::protocol::{self, Msg, Received};
use crate::audio::Mixer;
use crate::config::AudioSettings;
use crate::encode::{VideoEncoder, VideoSettings};
use crate::recording::muxer::Muxer;
use crate::recording::writer::{NewRecording, SAMPLE_RATE, Writer};

pub const FPS: u32 = 60;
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
            1
        }
    };
    // SAFETY: everything worth flushing is written; see above
    unsafe { libc::_exit(code) }
}

fn record_game(job: &Job) -> Result<()> {
    let gpu = Gpu::new(&job.gpu)?;
    let settings = AudioSettings::load()?;
    let audio = Capture::start(job.reaper, settings).context("capturing the audio")?;
    let socket = job.socket.as_raw_fd();
    let mut texture: Option<Texture> = None;
    request(socket)?;
    while !stopping() {
        match receive(socket, 100_000)? {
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
                        request(socket)?;
                    }
                }
            }
            Some(_) => {}
            None => {}
        }
    }
    drop(audio);
    gpu.close();
    Ok(())
}

/// One Recording, from the frame `image` holds.
fn record(job: &Job, socket: RawFd, audio: &Capture, image: &mut Image<'_>, shape: &Msg) -> Result<End> {
    let settings = VideoSettings { width: image.width, height: image.height, fps: FPS };
    // SAFETY: the image's frames context is initialised and outlives the encoder
    let mut encoder = unsafe {
        VideoEncoder::open_nvenc(settings, ffmpeg_next::format::Pixel::CUDA, image.frames_context())
            .context("opening NVENC")?
    };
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
    let muxer = Muxer::start(writer)?;

    // Opening the encoder took a while: the Recording starts with what the Game shows now, not with a frame
    // that would have to stand still until the first tick catches up
    fresh_frame(socket, image)?;
    let start = now_us();
    let mut mixer = Mixer::new();
    let mut frames: u64 = 0;
    let mut written: u64 = 0;
    let mut asked = false;
    let mut stats = Stats::default();
    let end = 'recording: loop {
        let due = (now_us() - start) as u64 * u64::from(FPS) / 1_000_000;
        while frames <= due {
            stats.encoding();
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
        if !asked {
            match request(socket) {
                Ok(()) => asked = true,
                Err(_) => break End::Gone,
            }
        }
        let video = frames * u64::from(SAMPLE_RATE) / u64::from(FPS);
        if !write_tracks(&muxer, audio, &mut mixer, start, &mut written, video.saturating_sub(AUDIO_LAG)) {
            break End::Failed;
        }

        let next = start + (frames * 1_000_000 / u64::from(FPS)) as i64;
        loop {
            if stopping() {
                break 'recording End::Stopped;
            }
            let wait = next - now_us();
            if wait <= 0 {
                break;
            }
            let Ok(message) = receive(socket, wait) else { break 'recording End::Gone };
            match message {
                Some((msg, sync)) if msg.kind == protocol::FRAME => {
                    let began = now_us();
                    wait_for(sync)?;
                    image.take();
                    stats.blitted(now_us() - began);
                    asked = false;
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
                }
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
    stats.log();
    Ok(end)
}

/// What a Recording's log says about how the frames kept up.
#[derive(Default)]
struct Stats {
    /// A new image was blitted since the last frame was encoded.
    fresh: bool,
    encoded: u64,
    /// Frames encoded with the same image as the one before.
    repeated: u64,
    longest_wait_us: i64,
    waits_over_20ms: u64,
}

impl Stats {
    fn blitted(&mut self, wait_us: i64) {
        self.fresh = true;
        self.longest_wait_us = self.longest_wait_us.max(wait_us);
        self.waits_over_20ms += u64::from(wait_us > 20_000);
        if wait_us > 30_000 {
            log::info!("waited {} ms for a frame's blit", wait_us / 1000);
        }
    }

    fn encoding(&mut self) {
        self.encoded += 1;
        self.repeated += u64::from(!std::mem::take(&mut self.fresh));
    }

    fn log(&self) {
        log::info!(
            "blit waits: longest {} ms, {} over 20 ms; {} of {} frames repeat the one before",
            self.longest_wait_us / 1000,
            self.waits_over_20ms,
            self.repeated,
            self.encoded
        );
    }
}

/// Takes the Game's next frame, if it comes within a second (a paused or minimised Game may not present).
fn fresh_frame(socket: RawFd, image: &mut Image<'_>) -> Result<()> {
    request(socket)?;
    let deadline = now_us() + 1_000_000;
    while now_us() < deadline && !stopping() {
        match receive(socket, deadline - now_us())? {
            Some((msg, sync)) if msg.kind == protocol::FRAME => {
                wait_for(sync)?;
                image.take();
                break;
            }
            Some((msg, fd)) if msg.kind == protocol::TEXTURE => {
                image.replace(&msg, fd.context("an image without its dmabuf")?.as_raw_fd())?;
            }
            _ => {}
        }
    }
    Ok(())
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
