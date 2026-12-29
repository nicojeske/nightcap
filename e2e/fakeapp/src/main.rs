//! fakeapp: Nightcap's synthetic test game and fake apps. See `contract.json` and README.md.
mod audio;
mod colour;
mod contract;
mod frame;
mod name;
mod window;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};

use contract::CONTRACT;

#[derive(Parser)]
#[command(version, about = "Nightcap's synthetic test game and fake apps", args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the analysis contract (JSON).
    Contract,
    /// Draw one game frame to a PGM image, as the GPU would.
    Frame {
        #[arg(long)]
        frame: u32,
        #[arg(long, default_value_t = 0)]
        time_ms: u64,
        #[arg(long, value_parser = parse_size, default_value = "1920x1080")]
        size: (u32, u32),
        #[arg(long)]
        out: PathBuf,
    },
    /// Write a role's tone from t = 0 to a WAV file (e.g. to feed a virtual mic).
    Tone {
        #[arg(long, value_enum)]
        role: Role,
        #[arg(long)]
        seconds: f64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Play a WAV file (48 kHz stereo 16-bit) once, e.g. speech into a virtual cable's input.
    Play {
        #[arg(long)]
        file: PathBuf,
        /// Playback device, as for a run; default: the default one.
        #[arg(long)]
        device: Option<String>,
    },
}

#[derive(Args)]
struct RunArgs {
    /// What to pretend to be: the game draws a window and plays its tone, the others only play theirs.
    #[arg(long, value_enum, default_value = "game")]
    role: Role,
    /// Process name to run under (hard link or copy of this binary); defaults to the role's.
    #[arg(long)]
    name: Option<String>,
    /// Keep the current process name.
    #[arg(long, conflicts_with = "name")]
    keep_name: bool,
    /// Audio stream name (PulseAudio media.name, WASAPI session name); defaults to the role's.
    #[arg(long)]
    stream_name: Option<String>,
    /// Playback device (PulseAudio sink name, or part of a WASAPI device's name); default: the default one.
    #[arg(long)]
    device: Option<String>,
    /// Stop after this many seconds; default: run until closed or signalled.
    #[arg(long)]
    duration: Option<f64>,
    /// Game window size in pixels.
    #[arg(long, value_parser = parse_size)]
    size: Option<(u32, u32)>,
    /// Frames per second for the game window; 0: as fast as it goes.
    #[arg(long)]
    fps: Option<f64>,
    /// Game window title; default "fakeapp <role>".
    #[arg(long)]
    title: Option<String>,
    /// Write a CSV of every frame: frame, t_us (render start since T0), work_us (render to present).
    #[arg(long)]
    frame_log: Option<PathBuf>,
    /// Don't play audio.
    #[arg(long)]
    no_audio: bool,
    /// Draw into an HDR10 surface (BT.2020 PQ), SDR white at the contract's paper white; implies --patches.
    #[arg(long)]
    hdr: bool,
    /// Draw the contract's colour patches.
    #[arg(long)]
    patches: bool,
    /// Draw a strip of noise that changes every frame: footage that fills any bit rate.
    #[arg(long)]
    noise: bool,
    /// Graphics backend for the game window; default: vulkan on Linux, dx12 on Windows.
    #[arg(long, value_enum)]
    backend: Option<Backend>,
    /// Give the game window a title bar and borders.
    #[arg(long)]
    windowed: bool,
    /// Open a 200x150 helper window first, and the game window this many seconds later.
    #[arg(long, value_name = "S")]
    helper: Option<f64>,
    /// No picture to record for the first S seconds (Linux: drawn with OpenGL; Windows: black).
    #[arg(long, value_name = "S")]
    no_picture: Option<f64>,
    /// Minimize at this time and draw nothing while minimized.
    #[arg(long, value_name = "S")]
    minimize_at: Option<f64>,
    /// For how long --minimize-at minimizes.
    #[arg(long, value_name = "S", default_value_t = 10.0)]
    minimize_for: f64,
    /// Give the game window another size at this time.
    #[arg(long, value_name = "S", requires = "resize_to")]
    resize_at: Option<f64>,
    /// The size --resize-at gives it.
    #[arg(long, value_parser = parse_size)]
    resize_to: Option<(u32, u32)>,
    /// Close the game window at this time and go on running.
    #[arg(long, value_name = "S")]
    drop_window_at: Option<f64>,
    /// Be a launcher: a 960x540 window, which after S seconds starts the game (with this run's other
    /// arguments) and stays until it ends.
    #[arg(long, value_name = "S")]
    launcher: Option<f64>,
}

/// The launcher's window: a Game window itself, smaller than the game's.
const LAUNCHER_SIZE: (u32, u32) = (960, 540);

/// This run's arguments without `--launcher` and `--frame-log`: what the launcher starts. The frame log is
/// the game's, so it goes to the game.
fn game_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let mut out = vec![];
    let mut args = args.skip(1);
    while let Some(arg) = args.next() {
        if arg == "--launcher" {
            args.next();
        } else {
            out.push(arg);
        }
    }
    out
}

#[derive(Clone, Copy, ValueEnum)]
enum Role {
    Game,
    Voice,
    Other,
    Mic,
}

impl Role {
    fn key(self) -> &'static str {
        match self {
            Role::Game => "game",
            Role::Voice => "voice",
            Role::Other => "other",
            Role::Mic => "mic",
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Backend {
    Vulkan,
    Dx12,
    Gl,
}

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.split_once('x').ok_or("expected WxH")?;
    Ok((w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?))
}

fn main() -> ExitCode {
    match real_main() {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("fakeapp: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::Contract) => {
            print!("{}", contract::JSON);
            Ok(0)
        }
        Some(Cmd::Frame { frame, time_ms, size, out }) => {
            let img = frame::rasterize(&frame::layout(frame, time_ms), size.0, size.1);
            let mut pgm = format!("P5\n{} {}\n255\n", size.0, size.1).into_bytes();
            pgm.extend_from_slice(&img);
            std::fs::write(&out, pgm).with_context(|| format!("write {}", out.display()))?;
            Ok(0)
        }
        Some(Cmd::Tone { role, seconds, out }) => {
            audio::write_wav(CONTRACT.role(role.key()), seconds, &out)?;
            Ok(0)
        }
        Some(Cmd::Play { file, device }) => {
            let stream = audio::Stream { app: "fakeapp", stream: "fakeapp play", device: device.as_deref() };
            audio::play_wav(&file, audio::open(&stream)?.as_mut(), &AtomicBool::new(false))?;
            Ok(0)
        }
        None => run(cli.run),
    }
}

fn run(a: RunArgs) -> Result<i32> {
    let role = CONTRACT.role(a.role.key());
    if !a.keep_name {
        let name = a.name.as_deref().unwrap_or(&role.process);
        if let Some(code) = name::become_named(name)? {
            return Ok(code);
        }
    }
    let t0 = Instant::now();
    let until = a.duration.map(|d| t0 + Duration::from_secs_f64(d));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed)).context("signal handler")?;
    }
    eprintln!(
        "fakeapp: role {} as {:?}, pid {}, tone {} Hz",
        a.role.key(),
        std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
        std::process::id(),
        role.tone_hz
    );

    let player = if a.no_audio {
        None
    } else {
        let (app, stream) = (
            std::env::current_exe()?.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            a.stream_name.clone().unwrap_or_else(|| role.stream.clone()),
        );
        let device = a.device.clone();
        let stop = stop.clone();
        let key = a.role.key();
        Some(std::thread::spawn(move || -> Result<()> {
            let mut sink = audio::open(&audio::Stream { app: &app, stream: &stream, device: device.as_deref() })?;
            audio::play(CONTRACT.role(key), sink.as_mut(), t0, until, &stop)
        }))
    };

    if role.window {
        let backend = a.backend.map(|b| match b {
            Backend::Vulkan => wgpu::Backends::VULKAN,
            Backend::Dx12 => wgpu::Backends::DX12,
            Backend::Gl => wgpu::Backends::GL,
        });
        let launcher = a.launcher.is_some();
        let script = window::Script {
            windowed: a.windowed,
            helper_s: a.helper,
            no_picture_s: a.no_picture,
            minimize_at_s: a.minimize_at,
            minimize_for_s: a.minimize_for,
            resize_at_s: a.resize_at,
            resize_to: a.resize_to.unwrap_or_default(),
            drop_window_at_s: a.drop_window_at,
            launch_at_s: a.launcher,
            then: if launcher { game_args(std::env::args_os()) } else { vec![] },
        };
        let size = a.size.unwrap_or(CONTRACT.video.default_size.into());
        let cfg = window::Config {
            script,
            title: a.title.unwrap_or_else(|| format!("fakeapp {}", a.role.key())),
            size: if launcher { LAUNCHER_SIZE } else { size },
            fps: a.fps.unwrap_or(CONTRACT.video.default_fps),
            frame_log: a.frame_log.filter(|_| !launcher),
            t0,
            until,
            stop: stop.clone(),
            backend,
            hdr: a.hdr,
            patches: a.patches || a.hdr,
            noise: a.noise,
        };
        let frames = window::run(cfg);
        stop.store(true, Ordering::Relaxed);
        let frames = frames?;
        let secs = t0.elapsed().as_secs_f64();
        eprintln!("fakeapp: {frames} frames in {secs:.2} s ({:.1} fps)", frames as f64 / secs);
    } else {
        while !stop.load(Ordering::Relaxed) && until.is_none_or(|u| Instant::now() < u) {
            if player.as_ref().is_some_and(|p| p.is_finished()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Relaxed);
    }
    if let Some(p) = player {
        match p.join() {
            Ok(r) => r.context("audio")?,
            Err(_) => bail!("audio thread panicked"),
        }
    }
    Ok(0)
}
