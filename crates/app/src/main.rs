//! `nightcap`: one binary for the supervisor (no arguments), the main process it runs, the main process's
//! workers, and the commands to it.

// A release build opens no console window when it is started from Explorer or the Run key.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

#[cfg(target_os = "linux")]
use anyhow::Context as _;
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use nightcap::buffer::{self, Buffer};
use nightcap::config::{BufferPrefs, Paths};
use nightcap::encode::{DISK_FULL_EXIT, NO_NVENC_EXIT, NoNvenc, disk_full};
use nightcap::hub::{Hub, restarted};
use nightcap::ipc::{self, Endpoint, Reply, Request, Server};
#[cfg(target_os = "linux")]
use nightcap::linux::daemon;
use nightcap::markers::Markers;
#[cfg(target_os = "linux")]
use nightcap::markers::key::Binder;
use nightcap::markers::key::Hotkeys;
use nightcap::removal::{self, Footage};
#[cfg(windows)]
use nightcap::windows::daemon;
use nightcap::{autostart, logfile, probe, settings, shell, steam_recording, supervisor};

/// Records your Steam games in the background.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Started by the version before an update: waits until it is gone
    #[arg(long, hide = true)]
    after_update: bool,
}

#[derive(Subcommand)]
enum Command {
    /// The main process (the supervisor runs it)
    #[command(hide = true)]
    Main {
        /// The one before it crashed
        #[arg(long)]
        restarted: bool,
    },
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
    /// Install the update that was found (what the tray menu's "Update to" does)
    #[command(hide = true)]
    InstallUpdate,
    /// Never record the Game that is running (the tray's "Don't record <Game>")
    #[command(hide = true)]
    Skip,
    /// Take Nightcap off this PC: autostart (and on Linux the Vulkan layer); footage and settings if asked
    Uninstall {
        /// Also delete the recordings and settings
        #[arg(long, conflicts_with = "keep_footage")]
        delete_footage: bool,
        /// Keep them, without asking
        #[arg(long)]
        keep_footage: bool,
    },
    /// The size of all footage (the Windows uninstaller asks this)
    #[command(hide = true)]
    FootageSize,
    /// Print what this PC records with (the main process asks this at start)
    #[command(hide = true)]
    Probe,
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
    #[cfg(windows)]
    attach_to_the_terminal();
    // windows' sizes and places in real pixels, whatever the screen's scale
    #[cfg(windows)]
    nightcap::windows::real_pixels();
    let cli = Cli::parse();
    // an uninstall may delete the log, which Windows doesn't allow for an open file
    let path = match cli.command {
        Some(Command::Uninstall { .. }) => Err(anyhow::anyhow!("not while uninstalling")),
        _ => logfile::this_users(),
    };
    // only a starting Nightcap moves the log: its workers and the commands append to it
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
            if e.downcast_ref::<NoNvenc>().is_some() {
                ExitCode::from(NO_NVENC_EXIT)
            } else if disk_full(&e) {
                ExitCode::from(DISK_FULL_EXIT)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

/// A command typed in a terminal (`nightcap status`, `--help`) prints there: a windows-subsystem build has
/// no console of its own. Output that is redirected stays where it was sent, and the main process and its
/// workers, which log to the file, stay detached.
#[cfg(windows)]
fn attach_to_the_terminal() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    if std::env::args_os().nth(1).is_some_and(|arg| !["main", "worker", "probe"].iter().any(|own| arg == *own)) {
        // SAFETY: no arguments to keep valid; it fails when the parent has no console, which is fine
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn run(cli: Cli) -> Result<()> {
    if cli.after_update {
        wait_for_the_old_version()?;
    }
    match cli.command {
        None => supervise(),
        Some(Command::Main { restarted }) => main_process(restarted),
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
                match &status.probe {
                    Some(probe) => println!("Encoder: {}", probe.line()),
                    None => println!("Encoder: still checking"),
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
        Some(Command::InstallUpdate) => {
            ipc::send(&Endpoint::of_this_user()?, Request::InstallUpdate)?;
            Ok(())
        }
        Some(Command::Uninstall { delete_footage, keep_footage }) => uninstall(delete_footage, keep_footage),
        Some(Command::FootageSize) => {
            print!("{}", Footage::of(&Paths::load()?).size());
            Ok(())
        }
        Some(Command::Probe) => probe_worker(),
        #[cfg(target_os = "linux")]
        Some(Command::Worker { root, appid, game, gpu, reaper }) => worker(root, appid, game, &gpu, reaper),
        #[cfg(windows)]
        Some(Command::Worker { root, appid, game, hwnd, pids }) => {
            nightcap::windows::worker::run(nightcap::windows::worker::Job { root, appid, game, hwnd, pids })
        }
    }
}

/// The Nightcap that installed this update quits once it has started us: until then it answers, and a
/// second launch would only open its window.
fn wait_for_the_old_version() -> Result<()> {
    let endpoint = Endpoint::of_this_user()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while ipc::send(&endpoint, Request::Status).is_ok() {
        if std::time::Instant::now() > deadline {
            bail!("the version before the update didn't quit");
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn probe_worker() -> Result<()> {
    nightcap::linux::probe()
}

#[cfg(windows)]
fn probe_worker() -> Result<()> {
    println!("{}", serde_json::to_string(&nightcap::windows::probe())?);
    Ok(())
}

/// Quits a running Nightcap, so its Recording is written, and removes it. Without either flag the footage
/// question is asked at a terminal; elsewhere the footage stays.
fn uninstall(delete_footage: bool, keep_footage: bool) -> Result<()> {
    let endpoint = Endpoint::of_this_user()?;
    if ipc::send(&endpoint, Request::Quit).is_ok() {
        let deadline = Instant::now() + Duration::from_secs(10);
        while ipc::send(&endpoint, Request::Status).is_ok() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        // it stops listening a moment before it is gone, with the log still open
        thread::sleep(Duration::from_millis(500));
    }
    let paths = Paths::load()?;
    let delete = delete_footage || (!keep_footage && asks_to_delete(&Footage::of(&paths))?);
    let left = removal::run(&paths, &logfile::this_users()?, delete)?;
    match (delete, left.first()) {
        (true, None) => println!("Removed, with the recordings and settings."),
        (true, Some(root)) => println!(
            "Removed. The recordings in {} couldn't be reached (is its disk plugged in?): they are still there, and \
             so are the settings.",
            root.display()
        ),
        (false, _) => println!("Removed."),
    }
    if cfg!(target_os = "linux") {
        println!("Delete the AppImage to finish.");
    }
    Ok(())
}

fn asks_to_delete(footage: &Footage) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    print!("Also delete recordings ({}) and settings? [y/N] ", footage.size());
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

fn supervise() -> Result<()> {
    // a second launch shows the window of the Nightcap that runs
    if ipc::send(&Endpoint::of_this_user()?, Request::Open).is_ok() {
        return Ok(());
    }
    supervisor::run()
}

fn main_process(after_a_crash: bool) -> Result<()> {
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
        log: logfile::this_users()?,
    };
    let hub = Arc::new(Hub::default());
    if after_a_crash {
        hub.raise(restarted());
    }
    probe::start(hub.clone())?;
    start_with_the_system(&paths);
    let steam_root = paths.steam_root.clone();
    let buffer = Arc::new(Buffer::open(&paths, BufferPrefs::load()?)?);
    hub.set_buffer(buffer.clone());
    set_up_markers(&hub, &paths, buffer.clone())?;
    // everything a Game needs is in place before `status` is answered
    let recorder = daemon::prepare(paths, buffer.clone())?;
    keep_the_buffer(&hub, buffer)?;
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
    let log = files.log.clone();
    shell::run(hub.clone(), files, move |hub| recorder.run(hub))?;
    if let Some(delete_footage) = hub.removal() {
        // not an error to end with: the supervisor would take it for a crash and start Nightcap again
        match Paths::load().and_then(|paths| removal::run(&paths, &log, delete_footage)) {
            Ok(left) => {
                left.iter().for_each(|root| log::warn!("can't reach {}: its recordings stay", root.display()));
                log::info!("removed Nightcap from this PC");
            }
            Err(e) => log::error!("can't remove Nightcap: {e:#}"),
        }
    }
    Ok(())
}

/// Puts the autostart entry the way the settings say, anew each time: the program may have moved.
fn start_with_the_system(paths: &Paths) {
    let applied = settings::load_autostart(&paths.settings).and_then(|on| autostart::apply(&paths.config_home, on));
    if let Err(e) = applied {
        log::warn!("can't set up starting with the system: {e:#}");
    }
}

/// Sweeps the Buffer, and moves its footage after the root changed, each on its own thread: a move takes
/// long, and the limits hold meanwhile.
fn keep_the_buffer(hub: &Arc<Hub>, buffer: Arc<Buffer>) -> Result<()> {
    let (sweeping, swept) = (buffer.clone(), hub.clone());
    thread::Builder::new().name("sweep".into()).spawn(move || {
        loop {
            sweeping.sweep(&swept);
            thread::sleep(buffer::SWEEP_EVERY);
        }
    })?;
    let hub = hub.clone();
    thread::Builder::new().name("move".into()).spawn(move || {
        loop {
            buffer.move_on(&hub);
            thread::sleep(buffer::SWEEP_EVERY);
        }
    })?;
    Ok(())
}

/// Markers go into the running Recording, from `nightcap marker`, the Marker hotkey and Steam's achievements.
fn set_up_markers(hub: &Arc<Hub>, paths: &Paths, buffer: Arc<Buffer>) -> Result<()> {
    #[cfg(target_os = "linux")]
    let language = {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Box::new(move || nightcap::steam::user::language(&home))
    };
    #[cfg(windows)]
    let language = Box::new(nightcap::windows::registry::language);
    let roots = Box::new(move || buffer.roots());
    let markers = Arc::new(Markers::following(roots, paths.steam_root.clone(), language));
    hub.set_markers(markers.clone());
    thread::Builder::new().name("achievements".into()).spawn(move || {
        loop {
            markers.poll(SystemTime::now());
            thread::sleep(Duration::from_secs(1));
        }
    })?;

    let exe = autostart::own_exe()?;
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
