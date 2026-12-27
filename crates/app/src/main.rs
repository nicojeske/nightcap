//! `nightcap`: one binary for the main process (no arguments), its workers, and the commands to it.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use nightcap::ipc::{self, Endpoint, Reply, Request};

/// Records your Steam games in the background.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// What Nightcap is doing, and what is wrong
    Status {
        /// For scripts
        #[arg(long)]
        json: bool,
    },
    /// Finish the Recording and quit
    Quit,
    /// Record one Game run (the main process starts this)
    #[command(hide = true)]
    Worker {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        appid: u32,
        #[arg(long)]
        game: String,
        /// The UUID of the GPU the Game renders on, in hex
        #[cfg(target_os = "linux")]
        #[arg(long)]
        gpu: String,
        /// The Game window's handle
        #[cfg(windows)]
        #[arg(long)]
        hwnd: isize,
        /// The Game's processes
        #[cfg(windows)]
        #[arg(long, value_delimiter = ',')]
        pids: Vec<u32>,
        /// The Game's reaper process
        #[cfg(target_os = "linux")]
        #[arg(long, default_value_t = 0)]
        reaper: u32,
    },
}

/// Everything goes to stderr, with the time since start.
struct Log(std::time::Instant);

impl log::Log for Log {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let pid = std::process::id();
            eprintln!("[nightcap {pid} {:8.3}] {} {}", self.0.elapsed().as_secs_f64(), record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

fn main() -> ExitCode {
    if log::set_logger(Box::leak(Box::new(Log(std::time::Instant::now())))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    // FFmpeg's own chatter (every segment it opens) has no place in Nightcap's log
    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Warning);
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nightcap: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        None => main_process(),
        Some(Command::Status { json }) => {
            let Reply::Status(status) = ipc::send(&Endpoint::of_this_user()?, Request::Status)? else {
                bail!("Nightcap didn't answer with its status");
            };
            if json {
                println!("{}", serde_json::to_string(&status)?);
            } else {
                match &status.recording {
                    Some(r) => println!("Recording {} ({})", r.game, r.appid),
                    None => println!("Waiting for a game"),
                }
                for warning in &status.warnings {
                    println!("Warning: {warning}");
                }
            }
            Ok(())
        }
        Some(Command::Quit) => {
            ipc::send(&Endpoint::of_this_user()?, Request::Quit)?;
            Ok(())
        }
        #[cfg(target_os = "linux")]
        Some(Command::Worker { root, appid, game, gpu, reaper }) => worker(root, appid, game, &gpu, reaper),
        #[cfg(windows)]
        Some(Command::Worker { root, appid, game, hwnd, pids }) => {
            nightcap::windows::worker::run(nightcap::windows::worker::Job { root, appid, game, hwnd, pids })
        }
    }
}

#[cfg(target_os = "linux")]
fn main_process() -> Result<()> {
    nightcap::linux::daemon::run(nightcap::config::Paths::load()?)
}

#[cfg(target_os = "linux")]
fn worker(root: PathBuf, appid: u32, game: String, gpu: &str, reaper: u32) -> Result<()> {
    use std::os::fd::{FromRawFd, OwnedFd};

    use anyhow::Context as _;
    use nightcap::linux::{daemon::WORKER_SOCKET, worker};

    let mut uuid = [0; 16];
    for (i, byte) in uuid.iter_mut().enumerate() {
        let hex = gpu.get(i * 2..i * 2 + 2).context("the GPU's UUID is 32 hex digits")?;
        *byte = u8::from_str_radix(hex, 16)?;
    }
    // SAFETY: the main process put the layer's connection there, and nothing else owns it
    let socket = unsafe {
        if libc::fcntl(WORKER_SOCKET, libc::F_GETFD) < 0 {
            bail!("the worker is started by Nightcap itself");
        }
        OwnedFd::from_raw_fd(WORKER_SOCKET)
    };
    worker::run(worker::Job { socket, root, appid, game, gpu: uuid, reaper })
}

#[cfg(windows)]
fn main_process() -> Result<()> {
    nightcap::windows::daemon::run(nightcap::config::Paths::load()?)
}
