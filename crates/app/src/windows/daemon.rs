//! The main process: finds the Games Steam runs, runs a worker per Game window and tells the hub what it does.

use std::collections::HashSet;
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::PCWSTR;

use super::{procs, registry, session, window};
use crate::config::Paths;
use crate::encode::NO_NVENC_EXIT;
use crate::hub::{Hub, NO_NVENC, RESTARTED, WORKER_FAILED, no_nvenc, worker_failed};
use crate::power::{Power, SLEEP_LIMIT};
use crate::recording::repair::repair_unfinished;
use crate::steam::names::{game_folder, game_name};
use crate::steam::runs::Runs;
use crate::workers::{Failures, Watch};

/// How long a Recording may take to end when Nightcap quits.
const QUIT_LIMIT: Duration = Duration::from_secs(30);
/// A worker that has run this long records again: the warning is over.
const WORKING_AFTER: Duration = Duration::from_secs(10);

struct Worker {
    child: Child,
    /// The run it records.
    run: u64,
    game: String,
    /// The Game's processes, as last told.
    pids: Vec<u32>,
    stopping: bool,
    since: Instant,
    watch: Watch,
    /// The watchdog killed it.
    hung: bool,
}

struct Daemon<'a> {
    hub: &'a Hub,
    paths: Paths,
    /// Once Steam is found.
    runs: Option<Runs>,
    worker: Option<Worker>,
    /// Holds the workers: they die when this process does.
    job: HANDLE,
    /// Runs that are not recorded (any more): not tried again.
    failed: HashSet<u64>,
    /// How often each run's workers failed.
    failures: Failures<u64>,
    /// The PC is going to sleep: nothing is recorded until it wakes.
    sleeping: bool,
    running: u32,
}

/// A recorder that is ready for Games, and doesn't record yet.
pub struct Recorder {
    paths: Paths,
}

/// Makes the root.
pub fn prepare(paths: Paths) -> Result<Recorder> {
    std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
    paths.write_pointer()?;
    // what a crash or a power cut left
    repair_unfinished(&paths.root);
    Ok(Recorder { paths })
}

impl Recorder {
    /// Records until the hub is told to quit.
    pub fn run(self, hub: &Hub) -> Result<()> {
        log::info!("waiting for a Game; recording into {}", self.paths.root.display());
        let mut daemon = Daemon {
            hub,
            paths: self.paths,
            runs: None,
            worker: None,
            job: kill_on_close_job().context("making the workers' job")?,
            failed: HashSet::new(),
            failures: Failures::default(),
            sleeping: false,
            running: 0,
        };
        // the first look finds a Game that is running already
        daemon.tick();
        let (changed, registry_changes) = mpsc::channel();
        thread::Builder::new().name("registry".into()).spawn(move || registry::watch(|| changed.send(()).is_ok()))?;

        let (announce, events) = mpsc::channel();
        session::watch(announce)?;
        let mut looked = Instant::now();
        while !hub.quitting() {
            // wakes early when Steam says a Game started or ended
            let changed = registry_changes.recv_timeout(Duration::from_millis(200)).is_ok();
            for event in events.try_iter() {
                daemon.power(event);
            }
            if changed && registry::running_appid() != daemon.running || looked.elapsed() >= Duration::from_millis(500)
            {
                daemon.tick();
                looked = Instant::now();
            }
        }
        daemon.stop(QUIT_LIMIT);
        Ok(())
    }
}

impl Daemon<'_> {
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
            if worker.since.elapsed() >= WORKING_AFTER {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
                self.hub.clear(RESTARTED);
            }
            if !worker.hung && worker.watch.stalled() {
                log::error!("the worker for {} writes nothing any more: killing it", worker.game);
                worker.hung = true;
                let _ = worker.child.kill();
            }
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
        let Some(run) = newest.filter(|_| !self.sleeping) else { return };
        if self.failed.contains(&run.id) {
            return;
        }
        let Some(hwnd) = window::game_window(&run.pids().collect()) else { return };
        let (id, appid) = (run.id, run.appid);
        let game = game_name(&steam_root, appid).unwrap_or_else(|| format!("App {appid}"));
        let pids = sorted(run.pids());
        match self.spawn(hwnd, appid, &game, &pids) {
            Ok(mut child) => {
                let Some(output) = child.stdout.take() else { return };
                self.hub.recording_started(appid, &game);
                let (watch, since) = (Watch::new(output), Instant::now());
                self.worker = Some(Worker { child, run: id, game, pids, stopping: false, since, watch, hung: false });
            }
            Err(e) => {
                log::error!("can't start a worker for {game}: {e:#}");
                self.count_failure(id, &game);
            }
        }
    }

    /// Ends the Recording before the PC sleeps or shuts down.
    fn power(&mut self, event: Power) {
        match event {
            Power::Sleep(done) => {
                log::info!("the PC goes to sleep");
                self.sleeping = true;
                self.stop(SLEEP_LIMIT);
                drop(done);
            }
            Power::Wake => {
                log::info!("the PC is awake");
                self.sleeping = false;
            }
            Power::Shutdown(done) => {
                log::info!("logging out or shutting down");
                self.stop(QUIT_LIMIT);
                self.hub.quit();
                drop(done);
            }
        }
    }

    fn spawn(&self, hwnd: isize, appid: u32, game: &str, pids: &[u32]) -> Result<Child> {
        let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
        let mut command = Command::new(exe);
        command.arg("worker").arg("--root").arg(&self.paths.root);
        command.args(["--appid", &appid.to_string(), "--game", game, "--hwnd", &hwnd.to_string()]);
        command.args(["--pids", &pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).creation_flags(CREATE_NO_WINDOW.0);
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
        let ended = match worker.child.try_wait() {
            Ok(None) => return,
            Ok(Some(status)) => Some(status),
            Err(e) => {
                log::error!("lost the worker: {e}");
                None
            }
        };
        let Some(worker) = self.worker.take() else { return };
        self.ended(worker, ended);
    }

    /// Takes in how a worker ended: a Recording it didn't finish is repaired, and a failure is counted.
    fn ended(&mut self, worker: Worker, status: Option<ExitStatus>) {
        self.hub.recording_ended();
        match status {
            Some(status) if status.success() => {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
                return;
            }
            _ => repair_unfinished(&self.paths.root),
        }
        if status.and_then(|s| s.code()) == Some(i32::from(NO_NVENC_EXIT)) {
            log::error!("no NVENC: this run of {} isn't recorded", worker.game);
            self.failed.insert(worker.run);
            self.hub.raise(no_nvenc(&worker.game));
        } else if !worker.stopping {
            let status = status.map_or_else(|| "lost".into(), |s| s.to_string());
            log::error!("the worker for {} failed ({status})", worker.game);
            self.count_failure(worker.run, &worker.game);
        }
    }

    /// After too many failures, this run of the Game isn't recorded any more, and Nightcap says so.
    fn count_failure(&mut self, run: u64, game: &str) {
        if self.failures.failed(run) {
            self.failed.insert(run);
            self.hub.raise(worker_failed(game));
        }
    }

    /// Ends the running Recording and waits up to `limit` for it to be written.
    fn stop(&mut self, limit: Duration) {
        let Some(mut worker) = self.worker.take() else { return };
        worker.stopping = true;
        drop(worker.child.stdin.take());
        let deadline = Instant::now() + limit;
        let status = loop {
            match worker.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline && !worker.watch.stalled() => {
                    thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    log::error!("the worker didn't finish: killing it");
                    let _ = worker.child.kill();
                    break worker.child.wait().ok();
                }
            }
        };
        self.ended(worker, status);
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
