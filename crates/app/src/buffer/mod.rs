//! The Buffer: all the footage Nightcap keeps, across Games. The sweep trims it to its limits, oldest first,
//! keeps the root's disk from filling up, and notices a root that isn't there. It also moves or discards
//! the footage when the root changes.

pub mod disk;
pub mod moving;
pub mod policy;
pub mod store;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde::Serialize;

use self::policy::{Disk, Footage, Limits, Plan, plan};
use self::store::Recording;
use crate::config::{BufferPrefs, Paths};
use crate::hub::{Hub, Section, Warning};
use crate::recording::repair::repair_unfinished;
use crate::settings;
use crate::warnings::Action;

/// What stays free on the root's disk.
pub const FLOOR: u64 = 10_000_000_000;
/// How often the Buffer is swept.
pub const SWEEP_EVERY: Duration = Duration::from_secs(2);
/// The running Recording's newest segments, which stay: its worker is at them.
const KEPT_OF_THE_RUNNING: usize = 2;

/// The warnings the Buffer raises.
pub const FLOOR_WARNING: &str = "buffer-floor";
pub const DISK_FULL: &str = "disk-full";
pub const ROOT_MISSING: &str = "root-missing";
pub const MOVE_FAILED: &str = "move-failed";

type FreeSpace = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

#[derive(Debug)]
struct State {
    root: PathBuf,
    /// The root before the last change, while its footage is still to be moved.
    moving_from: Option<PathBuf>,
    prefs: BufferPrefs,
    /// The Game being recorded, and since when (Unix seconds).
    running: Option<(u32, String, i64)>,
    missing: bool,
    /// The running Recording has to end.
    end: bool,
    progress: Option<Progress>,
    /// The move failed: it is tried again after a restart or another change.
    stuck: bool,
}

/// How far a move is.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// What the window shows of the Buffer.
#[derive(Serialize, Clone, Debug)]
pub struct Info {
    /// Oldest first.
    pub recordings: Vec<Held>,
    pub seconds: u64,
    pub bytes: u64,
    pub hours: f64,
    pub gb: f64,
    pub root: String,
    pub missing: bool,
    pub moving: Option<Progress>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Held {
    pub name: String,
    pub appid: u32,
    pub game: String,
    /// The first chunk ever, Unix seconds.
    pub start: i64,
    pub seconds: f64,
    pub bytes: u64,
    pub running: bool,
}

/// What lower limits would delete.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Preview {
    /// Per Recording's folder, the footage that goes from its start.
    pub cuts: HashMap<String, f64>,
    pub bytes: u64,
}

pub struct Buffer {
    settings: PathBuf,
    pointer: PathBuf,
    steam_root: Option<PathBuf>,
    free: FreeSpace,
    floor: u64,
    state: Mutex<State>,
    /// Held while footage is deleted or moved. Finished Recordings as last read, by folder.
    disk: Mutex<HashMap<PathBuf, (SystemTime, Recording)>>,
}

fn limits(prefs: BufferPrefs) -> Limits {
    Limits { ms: (prefs.hours * 3_600_000.0) as u64, bytes: (prefs.gb * 1e9) as u64 }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A root is there if it has its `video` folder: an unplugged disk's mount point has none.
fn present(root: &Path) -> bool {
    root.join("video").is_dir()
}

fn warning(id: &str, title: &str, body: String) -> Warning {
    let mut warning = Warning::new(id, Section::Buffer, title, body);
    warning.action = Some(Action { label: "Buffer & storage".into(), section: Section::Buffer });
    warning
}

impl Buffer {
    /// Takes over the root of `paths`: makes a new one, writes the pointer file and repairs what a crash
    /// left. A root used before that isn't there is left alone.
    pub fn open(paths: &Paths, prefs: BufferPrefs) -> Result<Buffer> {
        Buffer::open_with(paths, prefs, Box::new(disk::free_space), FLOOR)
    }

    fn open_with(paths: &Paths, prefs: BufferPrefs, free: FreeSpace, floor: u64) -> Result<Buffer> {
        let root = std::path::absolute(&paths.root)?;
        let used =
            std::fs::read_to_string(&paths.pointer).is_ok_and(|p| Path::new(p.trim_end_matches(['\n', '\r'])) == root);
        if !used || root == paths.default_root {
            std::fs::create_dir_all(root.join("video")).with_context(|| format!("creating {}", root.display()))?;
        }
        let state = State {
            root,
            moving_from: paths.move_from.clone(),
            prefs,
            running: None,
            missing: false,
            end: false,
            progress: None,
            stuck: false,
        };
        let buffer = Buffer {
            settings: paths.settings.clone(),
            pointer: paths.pointer.clone(),
            steam_root: paths.steam_root.clone(),
            free,
            floor,
            state: Mutex::new(state),
            disk: Mutex::default(),
        };
        buffer.write_pointer()?;
        buffer.repair();
        Ok(buffer)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The folder new Recordings go into.
    pub fn root(&self) -> PathBuf {
        self.state().root.clone()
    }

    /// Every folder with footage: the root, and the old one while its footage is moved.
    pub fn roots(&self) -> Vec<PathBuf> {
        let state = self.state();
        std::iter::once(state.root.clone()).chain(state.moving_from.clone()).collect()
    }

    fn write_pointer(&self) -> Result<()> {
        let dir = self.pointer.parent().context("the pointer file has no folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let root = self.root();
        crate::recording::writer::write_atomically(&self.pointer, format!("{}\n", root.display()))
    }

    pub fn recording_started(&self, appid: u32, game: &str) {
        let mut state = self.state();
        state.running = Some((appid, game.into(), unix_now()));
        state.end = false;
    }

    /// The running Recording is written: its worker has exited.
    pub fn recording_ended(&self) {
        let mut state = self.state();
        state.running = None;
        state.end = false;
    }

    /// The running Recording has to end: the disk is full with nothing left to trim, or the root is gone.
    pub fn must_end(&self) -> bool {
        self.state().end
    }

    /// The folder of the running Recording: the Game's newest that started when it did.
    fn running_folder(&self, recordings: &[Recording]) -> Option<PathBuf> {
        let (appid, _, since) = self.state().running.clone()?;
        let mine = recordings.iter().filter(|r| r.appid == appid && r.start >= since - 10);
        mine.max_by_key(|r| (r.start, r.name.clone())).map(Recording::folder)
    }

    /// All Recordings, oldest first, and which of them runs.
    fn scan(&self, cache: &mut HashMap<PathBuf, (SystemTime, Recording)>) -> (Vec<Recording>, Option<PathBuf>) {
        let mut recordings = vec![];
        let mut kept = HashMap::new();
        for root in self.roots() {
            for name in store::names(&root) {
                let folder = root.join("video").join(&name);
                let changed = store::changed(&root, &name);
                let cached = cache.get(&folder).filter(|(at, _)| Some(*at) == changed);
                let recording = match cached {
                    Some((_, recording)) => Some(recording.clone()),
                    None => store::read(&root, &name),
                };
                let Some(recording) = recording else { continue };
                if let Some(at) = changed {
                    kept.insert(folder, (at, recording.clone()));
                }
                recordings.push(recording);
            }
        }
        recordings.sort_by(|a, b| (a.start, &a.name).cmp(&(b.start, &b.name)));
        let running = self.running_folder(&recordings);
        // the running one changes under us
        if let Some(running) = &running {
            kept.remove(running);
        }
        *cache = kept;
        (recordings, running)
    }

    fn footage(&self, recordings: &[Recording], running: Option<&Path>) -> Vec<Footage> {
        let root = self.root();
        recordings
            .iter()
            .map(|r| {
                let is_running = running == Some(r.folder().as_path());
                Footage {
                    segments: r.segments(is_running).into_iter().map(|s| s.1).collect(),
                    keep: if is_running { KEPT_OF_THE_RUNNING } else { 0 },
                    on_disk: r.root == root || disk::same_disk(&r.root, &root),
                }
            })
            .collect()
    }

    /// Looks whether the root is there, and says so if not. Footage a crash or an unplugging left is
    /// repaired when it is back.
    fn look_for_the_root(&self, hub: &Hub) -> bool {
        let root = self.root();
        let there = present(&root);
        let was_missing = std::mem::replace(&mut self.state().missing, !there);
        if there {
            if was_missing {
                log::info!("the Buffer's folder is back: {}", root.display());
                self.repair();
            }
            hub.clear(ROOT_MISSING);
        } else if !was_missing {
            let body = format!(
                "The Buffer's folder {} isn't there: is its drive connected? Games aren't recorded until it \
                 is back. Nothing is written anywhere else.",
                root.display()
            );
            hub.raise(warning(ROOT_MISSING, "Buffer drive missing", body));
        }
        if !there {
            let mut state = self.state();
            state.end = state.running.is_some();
        }
        if there == was_missing {
            hub.changed();
        }
        there
    }

    /// Enforces the limits and the floor. Returns what the disk still lacks to the floor.
    pub fn sweep(&self, hub: &Hub) -> u64 {
        if !self.look_for_the_root(hub) {
            return 0;
        }
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut recordings, running) = self.scan(&mut cache);
        // the running one's manifest is its worker's, so a trim after the worker's last write is put right
        // once the Recording is over
        for recording in &mut recordings {
            let folder = recording.folder();
            if recording.manifest_is_behind() && running.as_deref() != Some(folder.as_path()) {
                cache.remove(&folder);
                if let Err(e) = store::repair(&recording.root, &recording.name) {
                    log::warn!("can't repair {}: {e:#}", recording.name);
                } else if let Some(repaired) = store::read(&recording.root, &recording.name) {
                    *recording = repaired;
                }
            }
        }
        let root = self.root();
        let free = (self.free)(&root);
        let disk = free.map(|free| Disk { free, floor: self.floor });
        let footage = self.footage(&recordings, running.as_deref());
        let Plan { cut, floor, short } = plan(&footage, limits(self.state().prefs), disk);
        let mut trimmed = false;
        for (recording, count) in recordings.iter().zip(cut) {
            if count == 0 {
                continue;
            }
            let is_running = running.as_deref() == Some(recording.folder().as_path());
            cache.remove(&recording.folder());
            trimmed = true;
            if let Err(e) = store::trim(recording, count, is_running) {
                log::warn!("can't trim {}: {e:#}", recording.name);
                break;
            }
        }
        drop(cache);
        if floor {
            let body = "Less than 10 GB is free on the Buffer's disk, so Nightcap is deleting the oldest \
                        footage sooner: the Buffer holds less than set. Recording goes on."
                .to_string();
            hub.raise(warning(FLOOR_WARNING, "Disk almost full: the Buffer is holding less than set", body));
        } else if free.is_some_and(|free| free >= self.floor + self.floor / 10) {
            hub.clear(FLOOR_WARNING);
        }
        if short > 0 {
            let game = {
                let mut state = self.state();
                state.end = state.running.is_some();
                state.running.as_ref().map(|r| r.1.clone())
            };
            if let Some(game) = game {
                self.raise_disk_full(hub, &game);
            }
        }
        if trimmed {
            hub.changed();
        }
        short
    }

    /// Whether a Recording of `game` may start now; if not, the warning says why and this run is skipped.
    pub fn ready(&self, hub: &Hub, game: &str) -> bool {
        let short = self.sweep(hub);
        if self.state().missing {
            return false;
        }
        if short > 0 {
            self.raise_disk_full(hub, game);
            return false;
        }
        true
    }

    fn raise_disk_full(&self, hub: &Hub, game: &str) {
        let body = format!(
            "{game} is no longer recorded because the disk ran out of space. What was written is kept. \
             Recording starts again at the next game once there is room."
        );
        hub.raise(warning(DISK_FULL, "Recording stopped: disk full", body));
    }

    /// A Recording of `game` ended because writing it failed for lack of space.
    pub fn out_of_space(&self, hub: &Hub, game: &str) {
        self.raise_disk_full(hub, game);
        self.repair();
    }

    /// The disk has no room at all, which is why a write would fail.
    pub fn disk_is_full(&self) -> bool {
        (self.free)(&self.root()).is_some_and(|free| free < 50_000_000)
    }

    /// Repairs every Recording that nothing writes.
    pub fn repair(&self) {
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (recordings, running) = self.scan(&mut cache);
        let listed: Vec<_> = self
            .roots()
            .into_iter()
            .flat_map(|root| store::names(&root).into_iter().map(move |name| (root.clone(), name)))
            .collect();
        drop(recordings);
        // what a writer that died left: the last chunk's real length is read from the chunk itself
        for root in self.roots() {
            repair_unfinished(&root, running.as_deref());
        }
        for (root, name) in listed {
            let folder = root.join("video").join(&name);
            if running.as_deref() == Some(folder.as_path()) {
                continue;
            }
            cache.remove(&folder);
            if let Err(e) = store::repair(&root, &name) {
                log::warn!("can't repair {name}: {e:#}");
            }
        }
    }

    pub fn info(&self) -> Info {
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (recordings, running) = self.scan(&mut cache);
        drop(cache);
        let held: Vec<Held> = recordings
            .iter()
            .filter_map(|r| {
                let is_running = running.as_deref() == Some(r.folder().as_path());
                let segments = r.segments(is_running);
                (!segments.is_empty()).then(|| Held {
                    name: r.name.clone(),
                    appid: r.appid,
                    game: r.game.clone(),
                    start: r.start,
                    seconds: segments.iter().map(|s| s.1.ms).sum::<u64>() as f64 / 1000.0,
                    bytes: segments.iter().map(|s| s.1.bytes).sum(),
                    running: is_running,
                })
            })
            .collect();
        let state = self.state();
        Info {
            seconds: held.iter().map(|h| h.seconds).sum::<f64>().round() as u64,
            bytes: held.iter().map(|h| h.bytes).sum(),
            recordings: held,
            hours: state.prefs.hours,
            gb: state.prefs.gb,
            root: state.root.display().to_string(),
            missing: state.missing,
            moving: state.progress,
        }
    }

    /// What `prefs` would delete at once.
    pub fn preview(&self, prefs: BufferPrefs) -> Preview {
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (recordings, running) = self.scan(&mut cache);
        drop(cache);
        let footage = self.footage(&recordings, running.as_deref());
        let cut = plan(&footage, limits(prefs), None).cut;
        let mut preview = Preview { cuts: HashMap::new(), bytes: 0 };
        for ((recording, footage), count) in recordings.iter().zip(footage).zip(cut) {
            if count == 0 {
                continue;
            }
            let gone = &footage.segments[..count];
            preview.cuts.insert(recording.name.clone(), gone.iter().map(|s| s.ms).sum::<u64>() as f64 / 1000.0);
            preview.bytes += gone.iter().map(|s| s.bytes).sum::<u64>();
        }
        preview
    }

    /// New limits apply at once.
    pub fn set_limits(&self, hub: &Hub, prefs: BufferPrefs) -> Result<()> {
        anyhow::ensure!(prefs.valid(), "the limits must be more than nothing");
        settings::save_buffer(&self.settings, prefs)?;
        self.state().prefs = prefs;
        self.sweep(hub);
        hub.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::store::tests::{files, make};
    use super::*;
    use crate::markers::timeline::{self, Entry};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const PREFS: BufferPrefs = BufferPrefs { hours: 6.0, gb: 64.0 };

    pub(crate) struct Fixture {
        pub dir: tempfile::TempDir,
        pub paths: Paths,
        pub free: Arc<AtomicU64>,
        pub hub: Hub,
    }

    impl Fixture {
        pub fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths {
                root: dir.path().join("root"),
                default_root: dir.path().join("root"),
                move_from: None,
                steam_root: Some(dir.path().join("steam")),
                data_home: dir.path().join("data"),
                pointer: dir.path().join("config/root"),
                config_home: dir.path().into(),
                settings: dir.path().join("config/settings.json"),
            };
            Fixture { dir, paths, free: Arc::new(AtomicU64::new(u64::MAX / 2)), hub: Hub::default() }
        }

        pub fn open(&self, prefs: BufferPrefs) -> Buffer {
            let free = self.free.clone();
            Buffer::open_with(&self.paths, prefs, Box::new(move |_| Some(free.load(Ordering::Relaxed))), 1000).unwrap()
        }

        pub fn root(&self) -> PathBuf {
            self.paths.root.clone()
        }

        fn warnings(&self) -> Vec<String> {
            self.hub.status().warnings.into_iter().map(|w| w.id).collect()
        }
    }

    /// Limits of `seconds` of footage and plenty of size.
    fn seconds(seconds: u32) -> BufferPrefs {
        BufferPrefs { hours: f64::from(seconds) / 3600.0, gb: 64.0 }
    }

    fn names(root: &Path) -> Vec<String> {
        files(&root.join("video"))
    }

    #[test]
    fn the_sweep_trims_the_oldest_footage_of_all_games() {
        let f = Fixture::new();
        let old = make(&f.root(), 1, 0, 6000, 10);
        let middle = make(&f.root(), 2, 1, 9000, 10);
        let new = make(&f.root(), 1, 2, 6000, 10);
        timeline::add(&f.root(), &middle, 0, &Entry::hotkey(100), 9000).unwrap();
        f.open(seconds(12)).sweep(&f.hub);
        assert_eq!(names(&f.root()), [new.clone(), middle.clone()]);
        assert!(!f.root().join("video").join(&old).exists());
        let segments =
            |name| store::read(&f.root(), name).unwrap().segments(false).iter().map(|s| s.0).collect::<Vec<_>>();
        assert_eq!((segments(&middle), segments(&new)), (vec![2, 3], vec![1, 2]));
        assert!(f.warnings().is_empty(), "the limits are no reason to warn");
    }

    #[test]
    fn a_trim_after_the_workers_last_manifest_is_put_right_once_the_recording_is_over() {
        let f = Fixture::new();
        let made = make(&f.root(), 7, 0, 7500, 10);
        let buffer = f.open(seconds(6));
        buffer.recording_started(7, "A Game");
        let name = crate::recording::info::folder_name(7, time::OffsetDateTime::now_utc());
        let folder = f.root().join("video").join(&name);
        std::fs::rename(f.root().join("video").join(&made), &folder).unwrap();
        // the worker has written its last manifest and is exiting
        buffer.sweep(&f.hub);
        buffer.recording_ended();
        buffer.sweep(&f.hub);
        let mpd = std::fs::read_to_string(folder.join("session.mpd")).unwrap();
        assert!(mpd.contains("startNumber=\"2\""), "{mpd}");
        assert!(mpd.contains("mediaPresentationDuration=\"PT4.5S\""), "{mpd}");
    }

    #[test]
    fn a_lowered_limit_applies_at_once_and_is_shown_before() {
        let f = Fixture::new();
        let old = make(&f.root(), 1, 0, 6000, 10);
        let new = make(&f.root(), 2, 1, 6000, 10);
        let buffer = f.open(PREFS);
        buffer.sweep(&f.hub);
        let preview = buffer.preview(seconds(3));
        assert_eq!(preview.cuts, HashMap::from([(old.clone(), 6.0), (new.clone(), 3.0)]));
        assert_eq!(preview.bytes, 180);
        assert_eq!(names(&f.root()).len(), 2, "a preview deletes nothing");
        buffer.set_limits(&f.hub, seconds(3)).unwrap();
        assert_eq!(names(&f.root()), [new]);
        assert_eq!(buffer.info().seconds, 3);
        assert_eq!(settings::load_buffer(&f.paths.settings).unwrap(), seconds(3));
        assert!(buffer.set_limits(&f.hub, seconds(0)).is_err());
    }

    #[test]
    fn the_floor_trims_and_warns_until_there_is_room_again() {
        let f = Fixture::new();
        make(&f.root(), 1, 0, 9000, 10);
        let buffer = f.open(PREFS);
        f.free.store(950, Ordering::Relaxed);
        assert_eq!(buffer.sweep(&f.hub), 0);
        assert_eq!(buffer.info().seconds, 6);
        assert_eq!(f.warnings(), [FLOOR_WARNING]);
        f.free.store(1010, Ordering::Relaxed);
        buffer.sweep(&f.hub);
        assert_eq!(f.warnings(), [FLOOR_WARNING], "barely above the floor");
        f.free.store(5000, Ordering::Relaxed);
        buffer.sweep(&f.hub);
        assert!(f.warnings().is_empty());
    }

    #[test]
    fn with_nothing_left_to_trim_no_recording_starts_and_the_running_one_ends() {
        let f = Fixture::new();
        let buffer = f.open(PREFS);
        f.free.store(10, Ordering::Relaxed);
        assert!(!buffer.ready(&f.hub, "A Game"));
        assert_eq!(f.warnings(), [DISK_FULL]);
        f.free.store(5000, Ordering::Relaxed);
        assert!(buffer.ready(&f.hub, "A Game"));
        buffer.recording_started(7, "A Game");
        f.free.store(10, Ordering::Relaxed);
        buffer.sweep(&f.hub);
        assert!(buffer.must_end());
        buffer.recording_ended();
        assert!(!buffer.must_end());
    }

    #[test]
    fn the_running_recordings_newest_segments_stay() {
        let f = Fixture::new();
        let buffer = f.open(seconds(3));
        buffer.recording_started(7, "A Game");
        // a folder whose name says it started with the Recording
        let name = crate::recording::info::folder_name(7, time::OffsetDateTime::now_utc());
        let made = make(&f.root(), 7, 0, 12_000, 10);
        std::fs::rename(f.root().join("video").join(made), f.root().join("video").join(&name)).unwrap();
        buffer.sweep(&f.hub);
        let info = buffer.info();
        assert_eq!((info.recordings.len(), info.seconds, info.recordings[0].running), (1, 6, true));
    }

    #[test]
    fn a_root_that_is_gone_is_warned_about_and_nothing_takes_its_place() {
        let f = Fixture::new();
        let mut paths_elsewhere = Fixture::new();
        paths_elsewhere.paths.root = f.dir.path().join("disk/nightcap");
        let elsewhere = paths_elsewhere.paths.root.clone();
        let buffer = paths_elsewhere.open(PREFS);
        let hub = &paths_elsewhere.hub;
        assert!(buffer.ready(hub, "A Game"));
        std::fs::rename(&elsewhere, f.dir.path().join("away")).unwrap();
        buffer.recording_started(7, "A Game");
        buffer.sweep(hub);
        assert!(buffer.must_end());
        buffer.recording_ended();
        assert!(!buffer.ready(hub, "A Game"));
        assert!(buffer.info().missing);
        assert_eq!(hub.status().warnings[0].id, ROOT_MISSING);
        assert!(!elsewhere.exists(), "nothing is made in its place");
        std::fs::rename(f.dir.path().join("away"), &elsewhere).unwrap();
        assert!(buffer.ready(hub, "A Game"));
        assert!(hub.status().warnings.is_empty());
    }

    #[test]
    fn a_root_used_before_isnt_made_again() {
        let mut f = Fixture::new();
        f.paths.root = f.dir.path().join("disk/nightcap");
        drop(f.open(PREFS));
        std::fs::remove_dir_all(f.dir.path().join("disk")).unwrap();
        let buffer = f.open(PREFS);
        assert!(!f.paths.root.exists());
        assert!(!buffer.ready(&f.hub, "A Game"));
        // the pointer still names it (docs/format.md: the disk is gone)
        assert!(std::fs::read_to_string(&f.paths.pointer).unwrap().contains("disk/nightcap"));
    }

    #[test]
    fn a_dead_workers_recording_is_repaired_only_once_the_buffer_hears_it_ended() {
        let f = Fixture::new();
        let buffer = f.open(PREFS);
        buffer.recording_started(7, "A Game");
        let name = crate::recording::info::folder_name(7, time::OffsetDateTime::now_utc());
        let made = make(&f.root(), 7, 0, 6000, 10);
        let folder = f.root().join("video").join(&name);
        std::fs::rename(f.root().join("video").join(made), &folder).unwrap();
        let tmp = folder.join("chunk-stream0-00003.m4s.tmp");
        std::fs::write(&tmp, "half").unwrap();
        buffer.repair();
        assert!(tmp.exists(), "the worker is at it");
        buffer.recording_ended();
        buffer.repair();
        assert!(!tmp.exists());
    }

    #[test]
    fn opening_repairs_what_a_crash_left() {
        let f = Fixture::new();
        let name = make(&f.root(), 7, 0, 6000, 10);
        let tmp = f.root().join("video").join(&name).join("chunk-stream0-00003.m4s.tmp");
        std::fs::write(&tmp, "half").unwrap();
        drop(f.open(PREFS));
        assert!(!tmp.exists());
    }
}
