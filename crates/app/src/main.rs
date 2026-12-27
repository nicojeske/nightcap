//! `nightcap`: one binary for the main process (no arguments), its workers, and the commands to it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use nightcap::config::Paths;
use nightcap::hub::Hub;
use nightcap::ipc::{self, Endpoint, Reply, Request, Server};
use nightcap::{logfile, shell};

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
        #[arg(long)]
        gpu: String,
        /// The Game's reaper process (Linux)
        #[arg(long, default_value_t = 0)]
        reaper: u32,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let path = logfile::this_users();
    // only a starting main process moves the log: its workers and the commands append to it
    if cli.command.is_none()
        && let Ok(path) = &path
    {
        logfile::rotate(path);
    }
    if log::set_logger(Box::leak(Box::new(logfile::Logger::open(path)))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    // FFmpeg's own chatter (every segment it opens) has no place in Nightcap's log
    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Warning);
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("{e:#}");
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
                    println!("Warning: {}. {}", warning.title, warning.body);
                }
            }
            Ok(())
        }
        Some(Command::Quit) => {
            ipc::send(&Endpoint::of_this_user()?, Request::Quit)?;
            Ok(())
        }
        Some(Command::Worker { root, appid, game, gpu, reaper }) => worker(root, appid, game, &gpu, reaper),
    }
}

fn main_process() -> Result<()> {
    let endpoint = Endpoint::of_this_user()?;
    // a second launch shows the window of the Nightcap that runs
    if ipc::send(&endpoint, Request::Open).is_ok() {
        return Ok(());
    }
    let server = Server::bind(&endpoint)?;
    let paths = Paths::load()?;
    let files =
        shell::Files { settings: paths.settings.clone(), root: paths.root.clone(), log: logfile::this_users()? };
    let hub = Arc::new(Hub::default());
    let serving = hub.clone();
    thread::Builder::new().name("ipc".into()).spawn(move || serving.serve(&server))?;
    shell::run(hub, files, move |hub| record(paths, hub))
}

#[cfg(target_os = "linux")]
fn record(paths: Paths, hub: &Hub) -> Result<()> {
    nightcap::linux::daemon::run(paths, hub)
}

/// Without a recorder, only the tray, the window and the command line run.
#[cfg(not(target_os = "linux"))]
fn record(_: Paths, hub: &Hub) -> Result<()> {
    log::warn!("recording on this system isn't built yet");
    while !hub.quitting() {
        thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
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

#[cfg(not(target_os = "linux"))]
fn worker(_: PathBuf, _: u32, _: String, _: &str, _: u32) -> Result<()> {
    bail!("recording on this system isn't built yet")
}
