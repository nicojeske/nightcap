//! What the running main process knows and shows: the Recording, the active warnings, and requests to
//! open the window or to quit. The recorder writes it; the command line, the tray and the window read it.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::buffer::Buffer;
use crate::ipc::{Game, Recording, Reply, Request, Server, Status};
use crate::markers::Markers;
use crate::markers::key::Hotkeys;
use crate::probe::Probe;
use crate::settings;
use crate::update::{UpdateStatus, Updates};
use crate::warnings::Warnings;
pub use crate::warnings::{
    Action, NO_NVENC, RESTARTED, Section, WORKER_FAILED, Warning, no_nvenc, no_nvenc_at_start, restarted, worker_failed,
};

/// What the tray and the window react to.
#[derive(Debug, Clone)]
pub enum Event {
    /// The status changed.
    Changed,
    /// A cause raised its warning: one desktop notification.
    Notify(Warning),
    /// Someone asked for the window.
    Open,
    /// The Marker hotkey was pressed; false: it was ignored.
    Marker(bool),
    /// News, not a warning: one desktop notification.
    Announce { title: String, body: String },
}

#[derive(Default)]
struct State {
    game: Option<Game>,
    recording: Option<(u32, String, Instant)>,
    /// The newest running Game, Skipped or not: what an update waits for.
    any_game: Option<String>,
    update: UpdateStatus,
    probe: Option<Probe>,
    /// Asked to take Nightcap off this PC once it has stopped, with the footage or without.
    removal: Option<bool>,
    warnings: Warnings,
    quitting: bool,
    stopped: bool,
}

type Observer = Box<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
pub struct Hub {
    state: Mutex<State>,
    changed: Condvar,
    observer: OnceLock<Observer>,
    markers: OnceLock<Arc<Markers>>,
    buffer: OnceLock<Arc<Buffer>>,
    hotkeys: OnceLock<Arc<Hotkeys>>,
    updates: OnceLock<Arc<Updates>>,
    /// When `nightcap marker` last came in, Unix milliseconds.
    marker_command: Mutex<Option<u64>>,
}

impl Hub {
    /// Answers the command line from this hub, for good. `settings` is the settings file.
    pub fn serve(&self, server: &Server, settings: &Path) {
        server.serve(|request| match request {
            Request::Skip => {
                let game = self.status().game;
                Reply::Skipped { game: game.filter(|g| self.skip(settings, g.appid)) }
            }
            Request::Status => Reply::Status(self.status()),
            Request::Open => {
                self.open();
                Reply::Done
            }
            Request::Marker => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                *self.marker_command.lock().unwrap_or_else(PoisonError::into_inner) = Some(now.as_millis() as u64);
                self.marker();
                if let Some(hotkeys) = self.hotkeys() {
                    hotkeys.command_received();
                }
                Reply::Done
            }
            Request::InstallUpdate => {
                if let Some(updates) = self.updates() {
                    updates.install();
                }
                Reply::Done
            }
            Request::Quit => {
                // the reply says the Recording is written
                if !self.quit_and_wait(Duration::from_secs(35)) {
                    log::warn!("the recorder didn't stop in time");
                }
                Reply::Done
            }
        });
    }

    /// Calls `observer` for every event from now on (one observer: the shell). Warnings raised before are
    /// notified now.
    pub fn observe(&self, observer: impl Fn(Event) + Send + Sync + 'static) {
        for warning in self.status().warnings.into_iter().filter(|w| !w.quiet) {
            observer(Event::Notify(warning));
        }
        let _ = self.observer.set(Box::new(observer));
        self.emit(Event::Changed);
    }

    fn emit(&self, event: Event) {
        if let Some(observer) = self.observer.get() {
            observer(event);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn status(&self) -> Status {
        let state = self.state();
        let recording = state.recording.as_ref().map(|(appid, game, since)| Recording {
            appid: *appid,
            game: game.clone(),
            seconds: since.elapsed().as_secs(),
        });
        Status {
            game: state.game.clone(),
            recording,
            warnings: state.warnings.active().to_vec(),
            update: state.update.clone(),
            probe: state.probe.clone(),
        }
    }

    /// What the probe at start found. Without NVENC, nothing will be recorded, unless something is already.
    pub fn probed(&self, probe: Probe) {
        let useless = !probe.hevc && !probe.av1;
        let recording = {
            let mut state = self.state();
            state.probe = Some(probe);
            state.recording.is_some()
        };
        if useless && !recording {
            self.raise(no_nvenc_at_start());
        }
        self.emit(Event::Changed);
    }

    /// Quits, then takes Nightcap off this PC (the main process does, once everything is written).
    pub fn request_removal(&self, delete_footage: bool) {
        self.state().removal = Some(delete_footage);
        self.quit();
    }

    pub fn removal(&self) -> Option<bool> {
        self.state().removal
    }

    /// "Don't record <Game>": makes `appid` a Skipped game. The recorder reads the settings file and ends its
    /// Recording. False (and logged) if the file couldn't be written.
    pub fn skip(&self, settings: &Path, appid: u32) -> bool {
        settings::set_skipped(settings, appid, true).inspect_err(|e| log::error!("can't skip the game: {e:#}")).is_ok()
    }

    /// The running Game Nightcap would record.
    pub fn game_running(&self, game: Option<&Game>) {
        let changed = {
            let mut state = self.state();
            let changed = state.game.as_ref() != game;
            state.game = game.cloned();
            changed
        };
        if changed {
            self.emit(Event::Changed);
        }
    }

    /// The newest running Game, Skipped or not, or none. The recorder tells.
    pub fn set_any_game(&self, game: Option<&str>) {
        let changed = {
            let mut state = self.state();
            let changed = state.any_game.as_deref() != game;
            state.any_game = game.map(Into::into);
            changed
        };
        if changed {
            self.emit(Event::Changed);
        }
    }

    /// The Game that runs or whose Recording is still being written: nothing may restart Nightcap then.
    pub fn busy(&self) -> Option<String> {
        let state = self.state();
        state.any_game.clone().or_else(|| state.recording.as_ref().map(|(_, game, _)| game.clone()))
    }

    pub fn set_update(&self, update: UpdateStatus) {
        let changed = {
            let mut state = self.state();
            let changed = state.update != update;
            state.update = update;
            changed
        };
        if changed {
            self.emit(Event::Changed);
        }
    }

    pub fn set_updates(&self, updates: Arc<Updates>) {
        let _ = self.updates.set(updates);
    }

    pub fn updates(&self) -> Option<&Arc<Updates>> {
        self.updates.get()
    }

    pub fn announce(&self, title: String, body: String) {
        self.emit(Event::Announce { title, body });
    }

    /// Where Markers go: told about every Recording from now on.
    pub fn set_markers(&self, markers: Arc<Markers>) {
        let _ = self.markers.set(markers);
    }

    pub fn set_buffer(&self, buffer: Arc<Buffer>) {
        let _ = self.buffer.set(buffer);
    }

    pub fn buffer(&self) -> Option<&Arc<Buffer>> {
        self.buffer.get()
    }

    /// The Marker hotkey was pressed (or its command ran).
    pub fn marker(&self) {
        let marked = self.markers.get().is_some_and(|m| m.press(SystemTime::now()));
        self.emit(Event::Marker(marked));
    }

    pub fn last_marker_command(&self) -> Option<u64> {
        *self.marker_command.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_hotkeys(&self, hotkeys: Arc<Hotkeys>) {
        let _ = self.hotkeys.set(hotkeys);
    }

    pub fn hotkeys(&self) -> Option<&Arc<Hotkeys>> {
        self.hotkeys.get()
    }

    /// Something the window shows changed outside the status.
    pub fn changed(&self) {
        self.emit(Event::Changed);
    }

    pub fn recording_started(&self, appid: u32, game: &str) {
        if let Some(markers) = self.markers.get() {
            markers.recording_started(appid, SystemTime::now());
        }
        if let Some(buffer) = self.buffer.get() {
            buffer.recording_started(appid, game);
        }
        self.state().recording = Some((appid, game.into(), Instant::now()));
        self.emit(Event::Changed);
    }

    pub fn recording_ended(&self) {
        if self.state().recording.take().is_some() {
            if let Some(markers) = self.markers.get() {
                markers.recording_ended(SystemTime::now());
            }
            self.emit(Event::Changed);
        }
    }

    /// Raises the warning of its cause. Only a cause that had none is notified.
    pub fn raise(&self, warning: Warning) {
        let new = self.state().warnings.raise(warning.clone());
        if new && !warning.quiet {
            log::warn!("warning: {}. {}", warning.title, warning.body);
            self.emit(Event::Notify(warning));
        }
        self.emit(Event::Changed);
    }

    /// The cause `id` is gone.
    pub fn clear(&self, id: &str) {
        let was = self.state().warnings.clear(id);
        if was {
            log::info!("warning cleared: {id}");
            self.emit(Event::Changed);
        }
    }

    pub fn open(&self) {
        self.emit(Event::Open);
    }

    pub fn quit(&self) {
        self.state().quitting = true;
        self.changed.notify_all();
    }

    pub fn quitting(&self) -> bool {
        self.state().quitting
    }

    /// The recorder has written what it had and ended.
    pub fn recorder_stopped(&self) {
        self.state().stopped = true;
        self.changed.notify_all();
    }

    /// Asks to quit and waits for the recorder to stop. False if it didn't in `timeout`.
    pub fn quit_and_wait(&self, timeout: Duration) -> bool {
        self.quit();
        let (state, _) = self
            .changed
            .wait_timeout_while(self.state(), timeout, |s| !s.stopped)
            .unwrap_or_else(PoisonError::into_inner);
        state.stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(id: &str) -> Warning {
        Warning::new(id, Section::Status, format!("{id} title"), "why")
    }

    fn watched() -> (Hub, Arc<Mutex<Vec<String>>>) {
        let hub = Hub::default();
        let notified = Arc::new(Mutex::new(vec![]));
        let seen = notified.clone();
        hub.observe(move |e| {
            if let Event::Notify(w) = e {
                seen.lock().unwrap().push(w.id);
            }
        });
        (hub, notified)
    }

    fn ids(hub: &Hub) -> Vec<String> {
        hub.status().warnings.into_iter().map(|w| w.id).collect()
    }

    #[test]
    fn a_cause_raised_twice_notifies_once() {
        let (hub, notified) = watched();
        hub.raise(warning("disk"));
        hub.raise(warning("disk"));
        assert_eq!(*notified.lock().unwrap(), ["disk"]);
        assert_eq!(ids(&hub), ["disk"]);
    }

    #[test]
    fn a_cleared_and_raised_again_cause_notifies_again() {
        let (hub, notified) = watched();
        hub.raise(warning("disk"));
        hub.clear("disk");
        assert!(ids(&hub).is_empty());
        hub.raise(warning("disk"));
        assert_eq!(*notified.lock().unwrap(), ["disk", "disk"]);
    }

    #[test]
    fn every_cause_has_its_own_warning_and_the_latest_text_wins() {
        let (hub, notified) = watched();
        hub.raise(warning("disk"));
        hub.raise(warning("gpu"));
        hub.raise(Warning::new("disk", Section::Buffer, "full", "now"));
        assert_eq!(*notified.lock().unwrap(), ["disk", "gpu"]);
        assert_eq!(ids(&hub), ["disk", "gpu"]);
        assert_eq!(hub.status().warnings[0].title, "full");
    }

    #[test]
    fn the_recording_is_in_the_status_until_it_ends() {
        let (hub, _) = watched();
        assert!(hub.status().recording.is_none());
        hub.recording_started(7, "Portal 2");
        let recording = hub.status().recording.unwrap();
        assert_eq!((recording.appid, recording.game.as_str(), recording.seconds), (7, "Portal 2", 0));
        hub.recording_ended();
        assert!(hub.status().recording.is_none());
    }

    #[test]
    fn the_command_line_gets_the_status_and_opens_the_window() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let endpoint = crate::ipc::Endpoint::Path(dir.path().join("nightcap.sock"));
        #[cfg(windows)]
        let endpoint =
            crate::ipc::Endpoint::Pipe(format!("nightcap-hub-{}", dir.path().file_name().unwrap().to_string_lossy()));
        let server = Server::bind(&endpoint).unwrap();
        let (hub, _) = watched();
        let hub = Arc::new(hub);
        hub.raise(warning("disk"));
        let serving = hub.clone();
        let settings = dir.path().join("settings.json");
        let file = settings.clone();
        std::thread::spawn(move || serving.serve(&server, &file));
        let skip = || crate::ipc::send(&endpoint, Request::Skip).unwrap();
        assert_eq!(skip(), Reply::Skipped { game: None }, "nothing runs");
        let game = Game { appid: 7, name: "Portal 2".into() };
        hub.game_running(Some(&game));
        assert_eq!(skip(), Reply::Skipped { game: Some(game.clone()) });
        assert!(crate::settings::load_skipped(&settings).unwrap().contains(&7));
        let Reply::Status(status) = crate::ipc::send(&endpoint, Request::Status).unwrap() else { panic!() };
        assert_eq!(status.warnings, [warning("disk")]);
        assert_eq!(status.game, Some(game));
        assert_eq!(crate::ipc::send(&endpoint, Request::Open).unwrap(), Reply::Done);
    }

    #[test]
    fn the_probe_is_in_the_status_and_no_nvenc_is_warned_about() {
        let (hub, notified) = watched();
        assert_eq!(hub.status().probe, None);
        let probe = Probe { gpu: Some("RTX 4080".into()), hevc: true, av1: true };
        hub.probed(probe.clone());
        assert_eq!(hub.status().probe, Some(probe));
        assert!(ids(&hub).is_empty());
        hub.probed(Probe::default());
        assert_eq!(ids(&hub), [NO_NVENC]);
        assert_eq!(*notified.lock().unwrap(), [NO_NVENC]);
    }

    #[test]
    fn a_removal_asked_for_quits() {
        let (hub, _) = watched();
        assert_eq!(hub.removal(), None);
        hub.request_removal(true);
        assert!(hub.quitting());
        assert_eq!(hub.removal(), Some(true));
    }

    #[test]
    fn a_quiet_warning_isnt_notified() {
        let (hub, notified) = watched();
        hub.raise(warning("marker").quiet());
        assert!(notified.lock().unwrap().is_empty());
        assert_eq!(ids(&hub), ["marker"]);
    }

    #[test]
    fn a_marker_command_without_a_recording_is_ignored_but_remembered() {
        let (hub, events) = (Hub::default(), Arc::new(Mutex::new(vec![])));
        let seen = events.clone();
        hub.observe(move |e| {
            if let Event::Marker(marked) = e {
                seen.lock().unwrap().push(marked);
            }
        });
        assert_eq!(hub.last_marker_command(), None);
        hub.marker();
        assert_eq!(*events.lock().unwrap(), [false]);
    }

    #[test]
    fn a_quit_is_answered_once_the_recorder_has_stopped() {
        let hub = Arc::new(Hub::default());
        assert!(!hub.quitting());
        let waiting = hub.clone();
        let quit = std::thread::spawn(move || waiting.quit_and_wait(Duration::from_secs(5)));
        while !hub.quitting() {
            std::thread::yield_now();
        }
        assert!(!quit.is_finished());
        hub.recorder_stopped();
        assert!(quit.join().unwrap());
    }
}
