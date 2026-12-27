//! `nightcap`: one binary for the main process (no arguments), its workers, and the commands to it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use nightcap::config::Paths;
use nightcap::encode::{NO_NVENC_EXIT, NoNvenc};
use nightcap::hub::Hub;
use nightcap::ipc::{self, Endpoint, Reply, Request, Server};
#[cfg(target_os = "linux")]
use nightcap::linux::daemon;
use nightcap::markers::Markers;
#[cfg(target_os = "linux")]
use nightcap::markers::key::Binder;
use nightcap::markers::key::Hotkeys;
#[cfg(windows)]
use nightcap::windows::daemon;
use nightcap::{logfile, shell, steam_recording};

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
    /// Set a Marker in the running Recording (for a shortcut of your desktop)
    Marker,
    /// Finish the Recording and quit
    Quit,
    /// Never record the Game that is running (the tray's "Don't record <Game>")
    Skip,
    /// Exits successfully if `av1_nvenc` opens here (the main process asks this)
    #[command(hide = true)]
    ProbeAv1,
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

fn main() -> ExitCode {
    // windows' sizes and places in real pixels, whatever the screen's scale
    #[cfg(windows)]
    nightcap::windows::real_pixels();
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
            if e.downcast_ref::<NoNvenc>().is_some() { ExitCode::from(NO_NVENC_EXIT) } else { ExitCode::FAILURE }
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
        Some(Command::Skip) => {
            let Reply::Skipped { game } = ipc::send(&Endpoint::of_this_user()?, Request::Skip)? else {
                bail!("Nightcap didn't answer");
            };
            let Some(game) = game else { bail!("no Game is running") };
            println!("{} is now a Skipped game", game.name);
            Ok(())
        }
        Some(Command::Marker) => {
            ipc::send(&Endpoint::of_this_user()?, Request::Marker)?;
            Ok(())
        }
        Some(Command::Quit) => {
            ipc::send(&Endpoint::of_this_user()?, Request::Quit)?;
            Ok(())
        }
        Some(Command::ProbeAv1) => probe_av1(),
        #[cfg(target_os = "linux")]
        Some(Command::Worker { root, appid, game, gpu, reaper }) => worker(root, appid, game, &gpu, reaper),
        #[cfg(windows)]
        Some(Command::Worker { root, appid, game, hwnd, pids }) => {
            nightcap::windows::worker::run(nightcap::windows::worker::Job { root, appid, game, hwnd, pids })
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_av1() -> Result<()> {
    nightcap::linux::probe_av1()
}

#[cfg(windows)]
fn probe_av1() -> Result<()> {
    nightcap::windows::probe_av1()
}

fn main_process() -> Result<()> {
    let endpoint = Endpoint::of_this_user()?;
    // a second launch shows the window of the Nightcap that runs
    if ipc::send(&endpoint, Request::Open).is_ok() {
        return Ok(());
    }
    let server = Server::bind(&endpoint)?;
    let paths = Paths::load()?;
    let files = shell::Files {
        settings: paths.settings.clone(),
        steam_root: paths.steam_root.clone(),
        root: paths.root.clone(),
        log: logfile::this_users()?,
    };
    let hub = Arc::new(Hub::default());
    let steam_root = paths.steam_root.clone();
    set_up_markers(&hub, &paths)?;
    // everything a Game needs is in place before `status` is answered
    let recorder = daemon::prepare(paths)?;
    steam_recording::watch(hub.clone(), move || {
        // on Windows Steam may be installed while Nightcap runs
        let found = steam_root.clone();
        #[cfg(windows)]
        let found = found.or_else(nightcap::windows::registry::steam_path);
        found
    })?;
    let serving = hub.clone();
    let settings = files.settings.clone();
    thread::Builder::new().name("ipc".into()).spawn(move || serving.serve(&server, &settings))?;
    shell::run(hub, files, move |hub| recorder.run(hub))
}

/// Markers go into the running Recording, from `nightcap marker`, the Marker hotkey and Steam's achievements.
fn set_up_markers(hub: &Arc<Hub>, paths: &Paths) -> Result<()> {
    #[cfg(target_os = "linux")]
    let language = {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Box::new(move || nightcap::steam::user::language(&home))
    };
    #[cfg(windows)]
    let language = Box::new(nightcap::windows::registry::language);
    let markers = Arc::new(Markers::following(paths.root.clone(), paths.steam_root.clone(), language));
    hub.set_markers(markers.clone());
    thread::Builder::new().name("achievements".into()).spawn(move || {
        loop {
            markers.poll(SystemTime::now());
            thread::sleep(Duration::from_secs(1));
        }
    })?;

    // an AppImage's own binary is in a temporary mount
    let exe = match std::env::var_os("APPIMAGE") {
        Some(image) => PathBuf::from(image),
        None => std::env::current_exe().context("finding Nightcap's own binary")?,
    };
    let command = format!("\"{}\" marker", exe.display());
    let (hub, paths) = (hub.clone(), (paths.settings.clone(), paths.steam_root.clone(), paths.data_home.clone()));
    // the portal may take a while to answer: Nightcap doesn't wait for it
    thread::Builder::new().name("marker-hotkey".into()).spawn(move || {
        let (settings, steam, data_home) = paths;
        #[cfg(target_os = "linux")]
        let binder: Box<dyn Binder> = match nightcap::linux::portal::binder(hub.clone(), &data_home, &exe) {
            Ok(portal) => Box::new(portal),
            Err(e) => {
                log::info!("no shortcut portal, the desktop's own shortcuts have to do: {e:#}");
                Box::new(nightcap::markers::key::Command)
            }
        };
        #[cfg(windows)]
        let binder = {
            let _ = (data_home, exe);
            nightcap::windows::hotkey::binder(hub.clone())
        };
        let hotkeys = Hotkeys::new(settings, hub.clone(), binder, command);
        hotkeys.start(steam.as_deref());
        hub.set_hotkeys(hotkeys);
        hub.changed();
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn worker(root: PathBuf, appid: u32, game: String, gpu: &str, reaper: u32) -> Result<()> {
    use std::os::fd::{FromRawFd, OwnedFd};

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
