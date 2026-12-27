//! The main process: finds the Games Steam runs, runs a worker per Game window and tells the hub what it does.

use std::collections::{BTreeSet, HashSet};
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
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

use super::{procs, registry, session, window};
use crate::buffer::{Buffer, DISK_FULL};
use crate::config::Paths;
use crate::game_window::{Current, Watch, area, cant_capture, switch_to};
use crate::hub::{Hub, NO_NVENC, RESTARTED, Section, WORKER_FAILED, Warning, no_nvenc, worker_failed};
use crate::ipc::Game;
use crate::power::{Power, SLEEP_LIMIT};
use crate::report::{self, Report};
use crate::settings;
use crate::steam::names::{game_folder, game_name};
use crate::steam::runs::Runs;
use crate::workers::{Exit, Failures, Watchdog, exit_of};

/// A worker that has run this long records again: the warning is over.
const WORKING_AFTER: Duration = Duration::from_secs(10);
/// How long a Recording gets to be written when Nightcap quits.
const QUIT_LIMIT: Duration = Duration::from_secs(30);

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
    watchdog: Watchdog,
    /// The watchdog killed it.
    hung: bool,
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
    /// Runs that are not recorded (any more): not tried again.
    failed: HashSet<u64>,
    /// How often each run's workers failed.
    failures: Failures<u64>,
    /// The PC is going to sleep: nothing is recorded until it wakes.
    sleeping: bool,
    running: u32,
    /// The Skipped games.
    skipped: BTreeSet<u32>,
    /// The running Game that would be recorded.
    game: Option<Game>,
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
            failures: Failures::default(),
            sleeping: false,
            running: 0,
            skipped: BTreeSet::new(),
            game: None,
            captured: HashSet::new(),
            named: None,
            watched: None,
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
        // followed at once; a file that can't be read (being edited by hand) changes nothing
        if let Ok(skipped) = settings::load_skipped(&self.paths.settings) {
            self.skipped = skipped;
        }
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
        let newest = runs.newest(&self.skipped).map(|run| (run.id, run.appid, sorted(run.pids())));
        // an update waits for a Skipped game too
        let any = runs.newest(&BTreeSet::new()).map(|run| run.appid);
        self.show_game(newest.as_ref().map(|n| n.1));
        self.tell_of(&steam_root, any);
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
        let Some((id, appid, pids)) = newest.filter(|_| !self.sleeping) else { return };
        if self.failed.contains(&id) {
            return;
        }
        let largest = window::largest(&pids.iter().copied().collect(), None).map(|window| (window, window.1));
        let Some(window) = switch_to(None, largest) else { return };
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
                self.count_failure(id, &game);
            }
        }
    }

    /// Tells the hub which Game runs, Skipped or not; its name is read once.
    fn tell_of(&mut self, steam_root: &Path, running: Option<u32>) {
        if running != self.named.as_ref().map(|(appid, _)| *appid) {
            self.named = running.map(|appid| (appid, self.name_of(steam_root, appid)));
        }
        self.hub.set_any_game(self.named.as_ref().map(|(_, name)| name.as_str()));
    }

    /// Tells the hub which running Game would be recorded.
    fn show_game(&mut self, appid: Option<u32>) {
        if appid != self.game.as_ref().map(|g| g.appid) {
            // a Game is only ever found with Steam's folder known
            let steam_root = self.paths.steam_root.as_deref();
            self.game = appid.zip(steam_root).map(|(appid, root)| Game { appid, name: self.name_of(root, appid) });
            self.hub.game_running(self.game.as_ref());
        }
    }

    fn name_of(&self, steam_root: &Path, appid: u32) -> String {
        game_name(steam_root, appid).unwrap_or_else(|| format!("Game {appid}"))
    }

    fn hear_the_worker(&mut self) {
        let Some(worker) = &mut self.worker else { return };
        while let Ok(report) = worker.reports.try_recv() {
            worker.watchdog.observe(&report, Instant::now());
            match report {
                Report::Recording { width, height, .. } => {
                    worker.area = area(width, height);
                    worker.black = false;
                    worker.since = Some(Instant::now());
                    self.captured.insert(worker.run);
                    self.hub.recording_started(worker.appid, &worker.game);
                }
                Report::Black => worker.black = true,
                Report::Lost | Report::Found | Report::Waiting | Report::Busy => {}
            }
        }
        if worker.since.is_some_and(|since| since.elapsed() >= WORKING_AFTER) {
            self.hub.clear(WORKER_FAILED);
            self.hub.clear(NO_NVENC);
            self.hub.clear(RESTARTED);
            // not while this Recording is the one that filled the disk
            if !self.buffer.must_end() && !worker.stopping {
                self.hub.clear(DISK_FULL);
            }
        }
        if !worker.hung && worker.watchdog.stalled(Instant::now()) {
            log::error!("the worker for {} writes nothing any more: killing it", worker.game);
            worker.hung = true;
            let _ = worker.child.kill();
        }
    }

    /// Says so when the newest Game has run for a while without a picture Nightcap can record.
    fn watch(&mut self, steam_root: &Path, newest: Option<&(u64, u32, Vec<u32>)>) {
        // a run Nightcap has given up on already has its own warning
        let waiting =
            newest.filter(|(run, ..)| !self.captured.contains(run) && !self.failed.contains(run) && !self.sleeping);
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
            let title = format!("Nightcap can't record {game}");
            Warning::new(&cant_capture(appid), Section::Status, title, body).leads_to("Games", Section::Games)
        };
        self.hub.raise(warning);
    }

    /// `window` is the Game window and its area: another takes over from it only if it is larger.
    fn spawn(&self, window: (isize, u64), run: u64, appid: u32, game: &str, pids: Vec<u32>) -> Result<Worker> {
        let (window, area) = window;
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
            // also while it shows nothing but black, and so isn't recorded yet
            area,
            black: false,
            since: None,
            watchdog: Watchdog::new(Instant::now()),
            hung: false,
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
        self.ended(worker, ended);
    }

    /// Takes in how a worker ended: a Recording it didn't finish is repaired, and a failure is counted.
    fn ended(&mut self, worker: Worker, status: Option<ExitStatus>) {
        self.hub.recording_ended();
        // only now that the worker has exited does nothing write the Recording: the Buffer may repair it
        self.buffer.recording_ended();
        let code = status.and_then(|s| s.code());
        if code != Some(0) {
            self.buffer.repair();
        }
        match exit_of(code, worker.stopping, worker.since.is_some(), || self.buffer.disk_is_full()) {
            Exit::Finished => {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
            }
            Exit::NoNvenc => {
                log::error!("no NVENC: this run of {} isn't recorded", worker.game);
                self.failed.insert(worker.run);
                self.hub.raise(no_nvenc(&worker.game));
            }
            // no failure to try again after: recording resumes at the next Game start
            Exit::DiskFull => {
                log::error!("the disk is full: the Recording of {} ended", worker.game);
                self.failed.insert(worker.run);
                self.buffer.out_of_space(self.hub, &worker.game);
            }
            Exit::Failed => {
                let status = status.map_or_else(|| "lost".into(), |s| s.to_string());
                log::error!("the worker for {} failed ({status})", worker.game);
                self.count_failure(worker.run, &worker.game);
            }
            Exit::Stopped | Exit::Nothing => {}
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
        // forgotten here too, so the Game is shown again after the PC wakes
        self.show_game(None);
        let Some(mut worker) = self.worker.take() else { return };
        worker.stopping = true;
        drop(worker.child.stdin.take());
        let deadline = Instant::now() + limit;
        let status = loop {
            match worker.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline && !worker.stalled() => {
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
}

impl Worker {
    /// Whether the watchdog gives up on it, while nothing but that is asked of its reports.
    fn stalled(&mut self) -> bool {
        let now = Instant::now();
        for report in self.reports.try_iter() {
            self.watchdog.observe(&report, now);
        }
        self.watchdog.stalled(now)
    }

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
