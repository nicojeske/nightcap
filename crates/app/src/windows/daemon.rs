//! The main process: finds the Games Steam runs, runs a worker per Game window and answers the command line.

use std::collections::HashSet;
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::PCWSTR;

use super::{procs, registry, window};
use crate::config::Paths;
use crate::ipc::{Endpoint, Recording, Reply, Request, Server, Status};
use crate::steam::names::{game_folder, game_name};
use crate::steam::runs::Runs;

enum Event {
    Command(Request, mpsc::Sender<Reply>),
    Steam,
}

struct Worker {
    child: Child,
    /// The run it records.
    run: u64,
    appid: u32,
    game: String,
    /// The Game's processes, as last told.
    pids: Vec<u32>,
    stopping: bool,
}

struct Daemon {
    paths: Paths,
    /// Once Steam is found.
    runs: Option<Runs>,
    worker: Option<Worker>,
    /// Holds the workers: they die when this process does.
    job: HANDLE,
    /// Runs whose recording failed: not tried again.
    failed: HashSet<u64>,
    running: u32,
}

/// Runs until `nightcap quit`.
pub fn run(paths: Paths) -> Result<()> {
    let server = Server::bind(&Endpoint::of_this_user()?)?;
    std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
    paths.write_pointer()?;

    let (events, inbox) = mpsc::channel::<Event>();
    let (done, finished) = mpsc::channel::<()>();
    let commands = events.clone();
    thread::Builder::new().name("ipc".into()).spawn(move || {
        server.serve(|request| {
            let (reply, answer) = mpsc::channel();
            let answer = commands.send(Event::Command(request, reply)).ok().and_then(|()| answer.recv().ok());
            if request == Request::Quit {
                let _ = done.send(());
            }
            answer.unwrap_or(Reply::Done)
        })
    })?;

    log::info!("waiting for a Game; recording into {}", paths.root.display());
    let mut daemon = Daemon {
        paths,
        runs: None,
        worker: None,
        job: kill_on_close_job().context("making the workers' job")?,
        failed: HashSet::new(),
        running: 0,
    };
    // the first look finds a Game that is running already
    daemon.tick();
    thread::Builder::new()
        .name("registry".into())
        .spawn(move || registry::watch(|| events.send(Event::Steam).is_ok()))?;

    let mut looked = Instant::now();
    loop {
        match inbox.recv_timeout(Duration::from_millis(500)) {
            Ok(Event::Command(Request::Status, reply)) => drop(reply.send(Reply::Status(daemon.status()))),
            Ok(Event::Command(Request::Quit, reply)) => {
                daemon.stop();
                let _ = reply.send(Reply::Done);
                // let the answer leave before the process does
                let _ = finished.recv_timeout(Duration::from_secs(1));
                thread::sleep(Duration::from_millis(50));
                return Ok(());
            }
            Ok(Event::Steam) => {
                if registry::running_appid() != daemon.running {
                    daemon.tick();
                    looked = Instant::now();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the command listener ended"),
        }
        // commands can keep the wait from timing out
        if looked.elapsed() >= Duration::from_millis(500) {
            daemon.tick();
            looked = Instant::now();
        }
    }
}

impl Daemon {
    fn status(&self) -> Status {
        let recording = self.worker.as_ref().map(|w| Recording { appid: w.appid, game: w.game.clone() });
        Status { recording, warnings: vec![] }
    }

    fn tick(&mut self) {
        self.reap();
        if self.paths.steam_root.is_none() {
            self.paths.steam_root = registry::steam_path();
        }
        let Some(steam_root) = self.paths.steam_root.clone() else { return };
        let running = registry::running_appid();
        if running != self.running {
            log::info!("Steam's RunningAppID is {running} now");
            self.running = running;
        }
        let runs = self.runs.get_or_insert_with(|| Runs::new(&steam_root.to_string_lossy()));
        // nothing to look for while no Game runs
        let processes = if running != 0 || runs.any() { procs::processes() } else { vec![] };
        let steam = registry::steam_pid().filter(|&pid| {
            processes.iter().any(|p| p.pid == pid && p.exe.to_ascii_lowercase().ends_with(r"\steam.exe"))
        });
        let folder = |appid| game_folder(&steam_root, appid).map(|f| f.to_string_lossy().into_owned());
        runs.update(running, steam, procs::now(), &processes, folder);

        // only the newest running Game records
        let newest = runs.newest();
        if let Some(worker) = &mut self.worker {
            match newest.filter(|n| n.id == worker.run) {
                Some(run) if !worker.stopping => worker.tell(sorted(run.pids())),
                None if !worker.stopping => {
                    log::info!("{} is no longer the Game to record", worker.game);
                    drop(worker.child.stdin.take());
                    worker.stopping = true;
                }
                _ => {}
            }
            return;
        }
        let Some(run) = newest else { return };
        if self.failed.contains(&run.id) {
            return;
        }
        let Some(hwnd) = window::game_window(&run.pids().collect()) else { return };
        let (id, appid) = (run.id, run.appid);
        let game = game_name(&steam_root, appid).unwrap_or_else(|| format!("App {appid}"));
        let pids = sorted(run.pids());
        match self.spawn(hwnd, appid, &game, &pids) {
            Ok(child) => self.worker = Some(Worker { child, run: id, appid, game, pids, stopping: false }),
            Err(e) => {
                log::error!("can't start a worker for {game}: {e:#}");
                self.failed.insert(id);
            }
        }
    }

    fn spawn(&self, hwnd: isize, appid: u32, game: &str, pids: &[u32]) -> Result<Child> {
        let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
        let mut command = Command::new(exe);
        command.arg("worker").arg("--root").arg(&self.paths.root);
        command.args(["--appid", &appid.to_string(), "--game", game, "--hwnd", &hwnd.to_string()]);
        command.args(["--pids", &pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")]);
        command.stdin(Stdio::piped()).creation_flags(CREATE_NO_WINDOW.0);
        let mut child = command.spawn().context("starting the worker")?;
        // nothing records unsupervised
        // SAFETY: our job and the child's handle, open while `child` is
        if let Err(e) = unsafe { AssignProcessToJobObject(self.job, HANDLE(child.as_raw_handle())) } {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e).context("tying the worker to Nightcap");
        }
        Ok(child)
    }

    fn reap(&mut self) {
        let Some(worker) = &mut self.worker else { return };
        match worker.child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => {
                if !status.success() && !worker.stopping {
                    log::error!("the worker for {} failed ({status}): not recording this run", worker.game);
                    self.failed.insert(worker.run);
                }
                self.worker = None;
            }
            Err(e) => {
                log::error!("lost the worker: {e}");
                self.worker = None;
            }
        }
    }

    /// Ends the running Recording and waits for it to be written.
    fn stop(&mut self) {
        let Some(mut worker) = self.worker.take() else { return };
        drop(worker.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !matches!(worker.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        log::error!("the worker didn't finish: killing it");
        let _ = worker.child.kill();
        let _ = worker.child.wait();
    }
}

impl Worker {
    /// Tells the worker the Game's processes, if they changed.
    fn tell(&mut self, pids: Vec<u32>) {
        if pids == self.pids {
            return;
        }
        let line = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
        // a worker that is gone is reaped at the next look
        if let Some(stdin) = &mut self.child.stdin
            && writeln!(stdin, "{line}").is_ok()
        {
            self.pids = pids;
        }
    }
}

fn sorted(pids: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut pids: Vec<u32> = pids.collect();
    pids.sort_unstable();
    pids
}

/// A job whose processes are killed when its last handle closes: this process's, at the latest.
fn kill_on_close_job() -> Result<HANDLE> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: an unnamed job of our own; the structure and its size
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null())?;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        Ok(job)
    }
}
