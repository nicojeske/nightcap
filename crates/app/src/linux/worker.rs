//! The worker: one process per Game window (ADR 0003), a new Recording per size. It takes the frames the
//! Game's layer offers and what the PC plays, and writes a Recording from the first frame until the Game is
//! gone or it is told to stop. A new size of the window ends it and starts the next in the same process. A
//! window that is gone leaves its last frame standing for up to two minutes.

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
use super::protocol::{self, Msg, Received, SLOTS};
use super::repeats::{self, Repeats};
use super::ring::Ring;
use crate::audio::Mixer;
use crate::config::{AudioSettings, VideoPrefs, load_clean_mic};
use crate::encode::{self, DISK_FULL_EXIT, NO_NVENC_EXIT, NoNvenc, VideoEncoder, VideoSettings};
use crate::game_window::{Picture, Presence};
use crate::recording::muxer::Muxer;
use crate::recording::writer::{NewRecording, SAMPLE_RATE, Writer};
use crate::report::Report;

pub const FPS: u32 = 60;
/// How long a window that was said to present may take for its first frame.
const FIRST_FRAME_WITHIN: Duration = Duration::from_secs(10);
/// The size from which an allocation gets a mapping of its own. Fixed, glibc no longer raises it as big ones go.
const MAPPED_ALONE: libc::c_int = 512 * 1024;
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

/// The layer's ring of shared images as the worker sees it.
struct Frames {
    socket: RawFd,
    /// Each arrived frame with what says when its copy is done.
    ring: Ring<Option<OwnedFd>>,
    /// What the latest message read says about the window: there, or gone.
    there: Option<bool>,
    repeats: Repeats,
}

impl Frames {
    /// Asks for a frame presented at or after `at_us` into each free slot; `at_us` is called per slot.
    fn ask(&mut self, mut at_us: impl FnMut() -> i64) -> Result<()> {
        while let Some(slot) = self.ring.ask() {
            self.request(slot, at_us())?;
        }
        Ok(())
    }

    /// Asks for one, if a slot is free.
    fn ask_one(&mut self, at_us: i64) -> Result<()> {
        match self.ring.ask() {
            Some(slot) => self.request(slot, at_us),
            None => Ok(()),
        }
    }

    fn request(&mut self, slot: usize, at_us: i64) -> Result<()> {
        self.repeats.asked(slot, at_us, now_us());
        let mut msg = Msg::new(protocol::REQUEST);
        msg.slot = slot as u32;
        msg.time_us = at_us;
        if !protocol::send(self.socket, &msg, None) {
            bail!("the game's layer is gone");
        }
        Ok(())
    }

    /// Reads what the layer sent, waiting up to `timeout_us` for the first of it: frames go into the ring,
    /// new images of `image`'s size are bound to it. An image of another size is returned, its frame still to
    /// be read. An error: the Game is gone.
    fn read(&mut self, image: &mut Image<'_>, mut timeout_us: i64) -> Result<Option<Texture>> {
        while let Some((msg, fd)) = receive(self.socket, timeout_us)? {
            timeout_us = 0;
            if msg.kind == protocol::SHOWING && msg.width == 0 {
                self.there = Some(false);
            } else if msg.kind == protocol::FRAME {
                self.there = Some(true);
                self.repeats.arrived(msg.slot as usize, msg.time_us);
                self.ring.arrived(msg.slot as usize, msg.time_us, fd);
            } else if msg.kind == protocol::TEXTURE {
                let fd = fd.context("an image without its dmabuf")?;
                if (msg.width & !1, msg.height & !1) != (image.width, image.height) {
                    // the frames still queued are of the old size
                    self.ring.discard_arrived();
                    return Ok(Some(Texture { msg, fd }));
                }
                // the same window again (a new swapchain): the last frame stays until the next one
                image.bind(&msg, fd.as_raw_fd())?;
                self.there = Some(true);
            }
        }
        Ok(None)
    }

    /// Takes the newest arrived frame presented before `time_us` into `image`; true if there was one.
    fn take(&mut self, image: &Image<'_>, time_us: i64, stats: &mut Stats) -> Result<bool> {
        let Some((slot, sync)) = self.ring.newest_before(time_us) else { return Ok(false) };
        let began = now_us();
        wait_for(sync)?;
        image.take(slot)?;
        stats.blitted(now_us() - began);
        Ok(true)
    }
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
    // What the NVIDIA driver keeps of each frame's glFinish (some 21 bytes) it keeps in one array, which it moves
    // to one half as big again when full. In the heap the arrays left behind stay the process's, more than twice
    // what is kept; mapped on its own, each goes back when freed.
    // SAFETY: only sets the allocator's threshold
    unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, MAPPED_ALONE) };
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
    let mut frames =
        Frames { socket: job.socket.as_raw_fd(), ring: Ring::new(), there: None, repeats: Repeats::default() };
    // the first image says the size of the window
    let mut shape: Option<Texture> = None;
    Report::Waiting.send();
    // a layer that is gone by now leaves nothing to record
    let mut first_frame_by = Instant::now() + FIRST_FRAME_WITHIN;
    let alive = frames.ask_one(now_us()).is_ok();
    while alive && !stopping() && Instant::now() < first_frame_by {
        let Some(texture) = shape.take() else {
            let Ok(message) = receive(frames.socket, 100_000) else { break };
            match message {
                Some((msg, fd)) if msg.kind == protocol::TEXTURE => {
                    shape = Some(Texture { msg, fd: fd.context("an image without its dmabuf")? });
                }
                Some((msg, _)) if msg.kind == protocol::FRAME => bail!("a frame before its image"),
                _ => {}
            }
            continue;
        };
        let mut image = gpu.image(texture.msg.width, texture.msg.height)?;
        image.bind(&texture.msg, texture.fd.as_raw_fd())?;
        match record(job, &mut frames, &audio, &mut image)? {
            End::Gone | End::Stopped | End::Failed => break,
            End::Resized(next) => {
                log::info!("the window is {}x{} now: a new Recording", next.msg.width, next.msg.height);
                shape = Some(next);
                // the finished Recording's chunks are no longer due
                Report::Busy.send();
                first_frame_by = Instant::now() + FIRST_FRAME_WITHIN;
            }
        }
    }
    // a hang in the driver's teardown is watched too
    Report::Busy.send();
    drop(audio);
    gpu.close();
    Ok(())
}

/// One Recording of the Game's window at `image`'s size.
fn record(job: &Job, frames: &mut Frames, audio: &Capture, image: &mut Image<'_>) -> Result<End> {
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
    let mut stats = Stats::default();
    // Opening the encoder took a while: the Recording starts with what the Game shows now, not with a frame
    // that would have to stand still until the first tick catches up. Before the folder is made: its name and
    // nightcap.json's start are the first frame's time, which Markers are counted from
    let mut resized = fresh_frame(frames, image, &mut stats);
    let writer = Writer::create(&job.root, new, OffsetDateTime::now_utc)?;
    log::info!("recording {} at {}x{} into {}", job.game, image.width, image.height, writer.folder().display());
    let folder = writer.folder().into();
    let muxer = Muxer::start(writer)?;

    Report::Recording { width: image.width, height: image.height, folder }.send();

    frames.there = None;
    // what came before the first video frame isn't of this Recording
    frames.repeats.take();
    let start = now_us();
    let tick = |n: u64| start + (n * 1_000_000 / u64::from(FPS)) as i64;
    let mut mixer = Mixer::new(load_clean_mic()?);
    let mut encoded: u64 = 0;
    let mut written: u64 = 0;
    // the tick the next request is for
    let mut ahead: u64 = 0;
    // asks ahead, a tick per free slot: the layer goes on copying while we wait for the GPU
    let mut ask_ahead = |frames: &mut Frames, encoded: u64| {
        frames.ask(|| {
            ahead = ahead.clamp(encoded, encoded + SLOTS as u64 - 1);
            let at = tick(ahead);
            ahead += 1;
            at
        })
    };
    let mut presence = Presence::default();
    let mut connected = true;
    let lost = |frames: &mut Frames, presence: &mut Presence| {
        if presence.lost(Instant::now()) {
            frames.repeats.nothing_by(now_us());
            log::info!("the Game window is gone: holding its last frame");
            Report::Lost.send();
        }
    };
    // what the messages just read say about the window
    let heard = |frames: &mut Frames, presence: &mut Presence| match frames.there.take() {
        Some(false) => lost(frames, presence),
        Some(true) if presence.found() => {
            log::info!("the Game window is back");
            Report::Found.send();
        }
        _ => {}
    };
    let end = 'recording: loop {
        let state = presence.at(Instant::now());
        if state == Picture::Over {
            log::info!("the Game window has been gone too long: the Recording ends");
            break End::Gone;
        }
        let due = (now_us() - start) as u64 * u64::from(FPS) / 1_000_000;
        while state != Picture::Settling && encoded <= due {
            // what arrived while the GPU kept us waiting goes into the video frames it was presented for
            if connected && resized.is_none() {
                match frames.read(image, 0) {
                    Ok(read) => resized = read,
                    Err(_) => {
                        connected = false;
                        lost(frames, &mut presence);
                    }
                }
                heard(frames, &mut presence);
            }
            frames.take(image, tick(encoded), &mut stats)?;
            if connected && ask_ahead(frames, encoded).is_err() {
                connected = false;
                lost(frames, &mut presence);
            }
            if stats.encoding() {
                let gone = !connected || state != Picture::Shown;
                frames.repeats.repeated(tick(encoded.saturating_sub(1)), tick(encoded), gone);
            }
            let mut frame = image.frame()?;
            frame.set_pts(Some(encoded as i64));
            for packet in encoder.encode(&frame)? {
                if !muxer.video(packet) {
                    break 'recording End::Failed;
                }
            }
            encoded += 1;
        }
        if let Some(next) = resized.take() {
            break End::Resized(next);
        }
        // while the window settles nothing is encoded, and a frame must still be asked for to see it return
        if connected && ask_ahead(frames, encoded).is_err() {
            connected = false;
            lost(frames, &mut presence);
        }
        let video = encoded * u64::from(SAMPLE_RATE) / u64::from(FPS);
        if !write_tracks(&muxer, audio, &mut mixer, start, &mut written, video.saturating_sub(AUDIO_LAG)) {
            break End::Failed;
        }

        let mut next = tick(encoded);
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
            let Ok(read) = frames.read(image, wait) else {
                connected = false;
                lost(frames, &mut presence);
                continue;
            };
            heard(frames, &mut presence);
            if read.is_some() {
                resized = read;
                break;
            }
            // blitted as it arrives, so that it is ready at its tick
            frames.take(image, next, &mut stats)?;
        }
    };
    for packet in encoder.finish()? {
        muxer.video(packet);
    }
    // the last of the sound is still on its way from PipeWire
    thread::sleep(Duration::from_millis(100));
    let video = encoded * u64::from(SAMPLE_RATE) / u64::from(FPS);
    write_tracks(&muxer, audio, &mut mixer, start, &mut written, video);
    // says why, if the writing failed
    let folder = muxer.finish()?;
    log::info!("finished {} ({:.1} s)", folder.display(), encoded as f64 / f64::from(FPS));
    // a Game that is exiting presents nothing before its window goes
    frames.repeats.nothing_by(now_us());
    stats.log(&frames.repeats.take());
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

    /// True if the frame about to be encoded repeats the one before.
    fn encoding(&mut self) -> bool {
        self.encoded += 1;
        let repeats = !std::mem::take(&mut self.fresh);
        self.repeated += u64::from(repeats);
        repeats
    }

    fn log(&self, repeats: &repeats::Counts) {
        log::info!(
            "blit waits: longest {} ms, {} over 20 ms; {} of {} frames repeat the one before: {} with the window gone, \
             {} while the Game presented nothing, {} missed",
            self.longest_wait_us / 1000,
            self.waits_over_20ms,
            self.repeated,
            self.encoded,
            repeats.gone,
            repeats.idle,
            repeats.missed
        );
    }
}

/// Takes the Game's next frame, if it comes within a second (a paused or minimised Game may not present).
/// An image of another size is returned, as by `Frames::read`. A Game that is gone or an image that can't be
/// read shows up in the Recording's own loop.
fn fresh_frame(frames: &mut Frames, image: &mut Image<'_>, stats: &mut Stats) -> Option<Texture> {
    let take = |frames: &mut Frames, image: &Image<'_>, stats: &mut Stats| {
        frames.take(image, i64::MAX, stats).unwrap_or_else(|e| {
            log::warn!("can't read the Game's frame: {e:#}");
            false
        })
    };
    let resized = frames.read(image, 0).ok()?;
    if resized.is_some() {
        return resized;
    }
    // what is queued is old, but shows in case nothing newer comes
    take(frames, image, stats);
    let began = now_us();
    frames.ask_one(began).ok()?;
    let deadline = began + 1_000_000;
    while now_us() < deadline && !stopping() {
        let resized = frames.read(image, deadline - now_us()).ok()?;
        // a request from before may be answered first
        if resized.is_some() || take(frames, image, stats) {
            return resized;
        }
    }
    None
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
