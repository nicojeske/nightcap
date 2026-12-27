//! The main process: finds the Games Steam runs, runs a worker per Game window and tells the hub what it does.

use std::collections::HashSet;
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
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

use super::{procs, registry, window};
use crate::buffer::{Buffer, DISK_FULL};
use crate::config::Paths;
use crate::encode::{DISK_FULL_EXIT, NO_NVENC_EXIT};
use crate::game_window::{Current, Watch, area, cant_capture, switch_to};
use crate::hub::{Hub, NO_NVENC, Section, Warning, no_nvenc};
use crate::report::{self, Report};
use crate::steam::names::{game_folder, game_name};
use crate::steam::runs::Runs;

/// The warning of a Recording that failed.
const WORKER_FAILED: &str = "worker-failed";
/// A worker that has run this long records again: the warning is over.
const WORKING_AFTER: Duration = Duration::from_secs(10);

struct Worker {
    child: Child,
    /// The run it records.
    run: u64,
    appid: u32,
    game: String,
    /// The Game's processes, as last told.
    pids: Vec<u32>,
    stopping: bool,
    reports: mpsc::Receiver<Report>,
    hwnd: isize,
    /// Of the window it records.
    area: u64,
    /// The window shows nothing but black yet.
    black: bool,
    /// When its Recording started.
    since: Option<Instant>,
}

struct Daemon<'a> {
    hub: &'a Hub,
    paths: Paths,
    buffer: Arc<Buffer>,
    /// Once Steam is found.
    runs: Option<Runs>,
    worker: Option<Worker>,
    /// Holds the workers: they die when this process does.
    job: HANDLE,
    /// Runs whose recording failed: not tried again.
    failed: HashSet<u64>,
    running: u32,
    /// Runs that have been recorded: they can be captured.
    captured: HashSet<u64>,
    /// The newest running Game, as the hub was last told.
    named: Option<(u32, String)>,
    /// The newest run, while it isn't recorded.
    watched: Option<Watched>,
}

/// A run Nightcap has no picture of yet.
struct Watched {
    run: u64,
    appid: u32,
    watch: Watch,
    warned: bool,
}

/// A recorder that is ready for Games, and doesn't record yet.
pub struct Recorder {
    paths: Paths,
    buffer: Arc<Buffer>,
}

pub fn prepare(paths: Paths, buffer: Arc<Buffer>) -> Result<Recorder> {
    Ok(Recorder { paths, buffer })
}

impl Recorder {
    /// Records until the hub is told to quit.
    pub fn run(self, hub: &Hub) -> Result<()> {
        log::info!("waiting for a Game; recording into {}", self.buffer.root().display());
        let mut daemon = Daemon {
            hub,
            paths: self.paths,
            buffer: self.buffer,
            runs: None,
            worker: None,
            job: kill_on_close_job().context("making the workers' job")?,
            failed: HashSet::new(),
            running: 0,
            captured: HashSet::new(),
            named: None,
            watched: None,
        };
        // the first look finds a Game that is running already
        daemon.tick();
        let (changed, registry_changes) = mpsc::channel();
        thread::Builder::new().name("registry".into()).spawn(move || registry::watch(|| changed.send(()).is_ok()))?;

        let mut looked = Instant::now();
        while !hub.quitting() {
            // wakes early when Steam says a Game started or ended
            let changed = registry_changes.recv_timeout(Duration::from_millis(200)).is_ok();
            if changed && registry::running_appid() != daemon.running || looked.elapsed() >= Duration::from_millis(500)
            {
                daemon.tick();
                looked = Instant::now();
            }
        }
        daemon.stop();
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
        let newest = runs.newest().map(|run| (run.id, run.appid, sorted(run.pids())));
        self.tell_of(&steam_root, newest.as_ref().map(|&(_, appid, _)| appid));
        self.hear_the_worker();
        self.watch(&steam_root, newest.as_ref());
        if let Some(worker) = &mut self.worker {
            if worker.stopping {
                return;
            }
            if self.buffer.must_end() {
                log::warn!("ending the Recording of {}: the Buffer can't take more", worker.game);
                worker.stop();
                self.failed.insert(worker.run);
                return;
            }
            let Some((_, _, pids)) = newest.filter(|n| n.0 == worker.run) else {
                log::info!("{} is no longer the Game to record", worker.game);
                worker.stop();
                return;
            };
            let current = Current { area: worker.area, there: window::there(worker.hwnd) };
            let others = window::largest(&pids.iter().copied().collect(), Some(worker.hwnd));
            if switch_to(Some(current), others).is_some() {
                log::info!("{} has another window now", worker.game);
                worker.stop();
                return;
            }
            worker.tell(pids);
            return;
        }
        let Some((id, appid, pids)) = newest else { return };
        if self.failed.contains(&id) {
            return;
        }
        let Some(window) = switch_to(None, window::largest(&pids.iter().copied().collect(), None)) else { return };
        let game = self.name_of(&steam_root, appid);
        if !self.buffer.ready(self.hub, &game) {
            log::warn!("not recording this run of {game}");
            self.failed.insert(id);
            return;
        }
        match self.spawn(window, id, appid, &game, pids) {
            Ok(worker) => self.worker = Some(worker),
            Err(e) => {
                log::error!("can't start a worker for {game}: {e:#}");
                self.give_up(id, &game);
            }
        }
    }

    /// Tells the hub which Game runs; its name is read once.
    fn tell_of(&mut self, steam_root: &Path, running: Option<u32>) {
        if running != self.named.as_ref().map(|(appid, _)| *appid) {
            self.named = running.map(|appid| (appid, self.name_of(steam_root, appid)));
        }
        self.hub.set_game(self.named.as_ref().map(|(_, name)| name.as_str()));
    }

    fn name_of(&self, steam_root: &Path, appid: u32) -> String {
        game_name(steam_root, appid).unwrap_or_else(|| format!("App {appid}"))
    }

    fn hear_the_worker(&mut self) {
        let Some(worker) = &mut self.worker else { return };
        while let Ok(report) = worker.reports.try_recv() {
            match report {
                Report::Recording(width, height) => {
                    worker.area = area(width, height);
                    worker.black = false;
                    worker.since = Some(Instant::now());
                    self.captured.insert(worker.run);
                    self.hub.recording_started(worker.appid, &worker.game);
                }
                Report::Black => worker.black = true,
                Report::Lost | Report::Found => {}
            }
        }
        if worker.since.is_some_and(|since| since.elapsed() >= WORKING_AFTER) {
            self.hub.clear(WORKER_FAILED);
            self.hub.clear(NO_NVENC);
            // not while this Recording is the one that filled the disk
            if !self.buffer.must_end() && !worker.stopping {
                self.hub.clear(DISK_FULL);
            }
        }
    }

    /// Says so when the newest Game has run for a while without a picture Nightcap can record.
    fn watch(&mut self, steam_root: &Path, newest: Option<&(u64, u32, Vec<u32>)>) {
        // a run Nightcap has given up on already has its own warning
        let waiting = newest.filter(|(run, ..)| !self.captured.contains(run) && !self.failed.contains(run));
        if let Some(old) = self.watched.take_if(|w| waiting.is_none_or(|n| n.0 != w.run)) {
            self.hub.clear(&cant_capture(old.appid));
        }
        let Some(&(run, appid, ref pids)) = waiting else { return };
        let new = || Watched { run, appid, watch: Watch::new(Instant::now()), warned: false };
        let watched = self.watched.get_or_insert_with(new);
        // black counts only while the player looks at it
        if self.worker.as_ref().is_some_and(|w| w.black && !window::in_foreground(w.hwnd)) {
            watched.watch = Watch::new(Instant::now());
        }
        if watched.warned || !watched.watch.due(Instant::now(), None) {
            return;
        }
        watched.warned = true;
        let elevated = pids.iter().any(|&pid| procs::elevated(pid));
        let game = self.name_of(steam_root, appid);
        let warning = if elevated {
            let body = format!(
                "{game} runs with administrator rights, which Nightcap never asks for. Start it without them to \
                 record it."
            );
            Warning::new(
                &cant_capture(appid),
                Section::Status,
                format!("{game} runs as administrator; Nightcap can't record it"),
                body,
            )
        } else {
            let why = if self.worker.is_some() { "its window shows nothing but black" } else { "it has no window" };
            let body =
                format!("Nightcap can't see {game}'s picture: {why}. It starts recording by itself once it can.");
            Warning::new(&cant_capture(appid), Section::Status, format!("Nightcap can't record {game}"), body)
        };
        self.hub.raise(warning);
    }

    fn spawn(&self, window: isize, run: u64, appid: u32, game: &str, pids: Vec<u32>) -> Result<Worker> {
        let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
        let mut command = Command::new(exe);
        command.arg("worker").arg("--root").arg(self.buffer.root());
        command.args(["--appid", &appid.to_string(), "--game", game, "--hwnd", &window.to_string()]);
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
        let reports = child.stdout.take().context("the worker's reports")?;
        Ok(Worker {
            reports: report::listen(reports).context("reading the worker's reports")?,
            child,
            run,
            appid,
            game: game.into(),
            pids,
            stopping: false,
            hwnd: window,
            area: 0,
            black: false,
            since: None,
        })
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
        self.hub.recording_ended();
        self.buffer.recording_ended();
        match ended {
            Some(status) if status.success() => {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
            }
            Some(status) if status.code() == Some(i32::from(NO_NVENC_EXIT)) => {
                log::error!("no NVENC: this run of {} isn't recorded", worker.game);
                self.failed.insert(worker.run);
                self.hub.raise(no_nvenc(&worker.game));
            }
            Some(status)
                if status.code() == Some(i32::from(DISK_FULL_EXIT))
                    || (!worker.stopping && self.buffer.disk_is_full()) =>
            {
                log::error!("the disk is full: the Recording of {} ended", worker.game);
                self.failed.insert(worker.run);
                self.buffer.out_of_space(self.hub, &worker.game);
            }
            Some(status) if !worker.stopping => {
                log::error!("the worker for {} failed ({status})", worker.game);
                self.give_up(worker.run, &worker.game);
            }
            _ => {}
        }
    }

    /// Doesn't try to record this run of the Game again, and says so.
    fn give_up(&mut self, run: u64, game: &str) {
        self.failed.insert(run);
        let body = format!(
            "Nightcap's recorder stopped with an error, so this run of {game} isn't being recorded. \
             Nightcap tries again when you next start a game. The log says what went wrong."
        );
        self.hub.raise(Warning::new(WORKER_FAILED, Section::Status, format!("Recording {game} failed"), body));
    }

    /// Ends the running Recording and waits for it to be written.
    fn stop(&mut self) {
        let Some(mut worker) = self.worker.take() else { return };
        self.hub.recording_ended();
        drop(worker.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !matches!(worker.child.try_wait(), Ok(None)) {
                self.buffer.recording_ended();
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        log::error!("the worker didn't finish: killing it");
        let _ = worker.child.kill();
        let _ = worker.child.wait();
        self.buffer.recording_ended();
    }
}

impl Worker {
    /// Ends the Recording: closing its standard input says so.
    fn stop(&mut self) {
        drop(self.child.stdin.take());
        self.stopping = true;
    }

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
