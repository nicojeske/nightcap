//! Markers: what the Marker hotkey (or `nightcap marker`) and unlocked achievements put into the running
//! Recording's timeline.

pub mod key;
pub mod timeline;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use self::timeline::Entry;
use crate::recording::mpd::footage_end_ms;
use crate::steam::achievements::{self, Achievement, Id};

/// How long after a Recording's end an unlock that happened in it may still appear in Steam's file.
const LATE: Duration = Duration::from_secs(5 * 60);
/// How much earlier than the recorder's own word a Recording's first frame may be.
const SLACK: Duration = Duration::from_secs(1);

/// Whether an unlock at `unlocked` (Unix seconds), seen at `now`, belongs to a Recording from `start` to
/// `end` (None: running). All but `unlocked` are Unix milliseconds.
fn counts(unlocked: u64, start: u64, end: Option<u64>, now: u64) -> bool {
    // Steam's second may be the one the Recording started in
    let after_start = unlocked >= start / 1000;
    after_start && end.is_none_or(|end| unlocked * 1000 <= end && now <= end + LATE.as_millis() as u64)
}

fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The accounts' stats files of `appid`. A shortcut has none.
fn stats_files(steam: &Path, appid: u32) -> Vec<PathBuf> {
    let suffix = format!("_{appid}.bin");
    let entries = std::fs::read_dir(steam.join("appcache/stats"));
    let is_stats = |name: &str| name.starts_with("UserGameStats_") && name.ends_with(&suffix);
    let mut files: Vec<_> = entries
        .into_iter()
        .flatten()
        .flatten()
        .filter(|_| appid & 0x8000_0000 == 0)
        .filter(|e| e.file_name().to_str().is_some_and(is_stats))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

/// The Recording's folder, once its first frame has made it.
#[derive(Clone)]
struct Folder {
    name: String,
    /// The first frame, Unix milliseconds.
    start: u64,
}

/// A stats file as it was last read.
#[derive(Default)]
struct Copy {
    data: Vec<u8>,
    times: HashMap<Id, u64>,
}

struct Recording {
    appid: u32,
    since: SystemTime,
    ended: Option<SystemTime>,
    folder: Option<Folder>,
    stats: HashMap<PathBuf, Copy>,
    /// Steam's files can't be read: no achievement Markers.
    broken: bool,
}

type Lookup = Box<dyn Fn() -> Option<String> + Send + Sync>;
type Roots = Box<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// The Recordings that can still get a Marker.
pub struct Markers {
    /// The folders with footage: the root, and the old one while its footage is moved.
    roots: Roots,
    steam: Option<PathBuf>,
    /// The Steam client's language.
    language: Lookup,
    /// Oldest first; the last one is running if it hasn't ended.
    recordings: Mutex<Vec<Recording>>,
}

impl Markers {
    pub fn new(root: PathBuf, steam: Option<PathBuf>, language: String) -> Markers {
        Markers::following(Box::new(move || vec![root.clone()]), steam, Box::new(move || Some(language.clone())))
    }

    /// As [`Markers::new`], asking for the folders and the language whenever it needs them.
    pub fn following(roots: Roots, steam: Option<PathBuf>, language: Lookup) -> Markers {
        Markers { roots, steam, language, recordings: Mutex::default() }
    }

    fn recordings(&self) -> std::sync::MutexGuard<'_, Vec<Recording>> {
        self.recordings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn recording_started(&self, appid: u32, now: SystemTime) {
        let mut recording =
            Recording { appid, since: now, ended: None, folder: None, stats: HashMap::new(), broken: false };
        for file in self.steam.iter().flat_map(|steam| stats_files(steam, appid)) {
            // unreadable now: the first poll judges it
            let Ok(data) = std::fs::read(&file) else { continue };
            if let Some(times) = achievements::unlock_times(&data) {
                recording.stats.insert(file, Copy { data, times });
            }
        }
        let mut recordings = self.recordings();
        // a Recording this one takes over from (the Game window has a new size) ends here
        if let Some(running) = recordings.last_mut().filter(|r| r.ended.is_none()) {
            running.ended = Some(now);
        }
        recordings.push(recording);
    }

    pub fn recording_ended(&self, now: SystemTime) {
        let mut recordings = self.recordings();
        if let Some(running) = recordings.last_mut().filter(|r| r.ended.is_none()) {
            running.ended = Some(now);
            self.locate(running);
        }
    }

    /// Finds the folder the running Recording writes into.
    fn locate(&self, recording: &mut Recording) {
        if recording.folder.is_some() {
            return;
        }
        let prefix = format!("bg_{}_", recording.appid);
        let earliest = millis(recording.since.checked_sub(SLACK).unwrap_or(recording.since));
        let videos = (self.roots)().into_iter().map(|root| std::fs::read_dir(root.join("video")));
        let folders = videos.flat_map(|dir| dir.into_iter().flatten().flatten());
        recording.folder = folders
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok().filter(|n| n.starts_with(&prefix))?;
                let info = std::fs::read(entry.path().join("nightcap.json")).ok()?;
                let info: serde_json::Value = serde_json::from_slice(&info).ok()?;
                let start = OffsetDateTime::parse(info["start"].as_str()?, &Rfc3339).ok()?;
                let start = u64::try_from(start.unix_timestamp_nanos() / 1_000_000).ok()?;
                (start >= earliest).then_some(Folder { name, start })
            })
            .max_by_key(|f| f.start);
    }

    /// The Marker hotkey, pressed at `at`. False: ignored, as nothing is being recorded.
    pub fn press(&self, at: SystemTime) -> bool {
        let mut recordings = self.recordings();
        let Some(running) = recordings.last_mut().filter(|r| r.ended.is_none()) else { return false };
        self.locate(running);
        let Some(folder) = &running.folder else { return false };
        let time = millis(at).saturating_sub(folder.start);
        self.write(folder, &Entry::hotkey(time), time)
    }

    /// The root that holds the Recording (it may have moved); none if the Buffer trimmed it away.
    fn root_of(&self, folder: &Folder) -> Option<PathBuf> {
        (self.roots)().into_iter().find(|root| root.join("video").join(&folder.name).exists())
    }

    fn write(&self, folder: &Folder, entry: &Entry, end: u64) -> bool {
        let Some(root) = self.root_of(folder) else { return false };
        match timeline::add(&root, &folder.name, folder.start / 1000, entry, end) {
            Ok(_) => true,
            Err(e) => {
                log::error!("can't write a Marker of {}: {e:#}", folder.name);
                false
            }
        }
    }

    /// Looks at Steam's stats files for new unlocks, and forgets the Recordings no unlock can reach.
    pub fn poll(&self, now: SystemTime) {
        let mut recordings = self.recordings();
        for recording in recordings.iter_mut() {
            if recording.ended.is_none() {
                self.locate(recording);
            }
            self.look(recording, now);
        }
        recordings.retain(|r| r.ended.is_none_or(|end| now.duration_since(end).unwrap_or_default() <= LATE));
    }

    fn look(&self, recording: &mut Recording, now: SystemTime) {
        let (Some(steam), Some(folder)) = (&self.steam, recording.folder.clone()) else { return };
        if recording.broken {
            return;
        }
        for file in stats_files(steam, recording.appid) {
            let Ok(data) = std::fs::read(&file) else { continue };
            let copy = recording.stats.entry(file.clone()).or_default();
            if copy.data == data {
                // unparseable twice running: it isn't just caught half written
                if !data.is_empty() && achievements::unlock_times(&data).is_none() {
                    log::warn!("can't read {}: no achievement Markers", file.display());
                    recording.broken = true;
                    return;
                }
                continue;
            }
            let Some(times) = achievements::unlock_times(&data) else {
                copy.data = data;
                continue;
            };
            let end = recording.ended.map(millis);
            let mut new: Vec<_> = times
                .iter()
                .filter(|(id, time)| copy.times.get(id) != Some(time))
                .filter(|&(_, &time)| counts(time, folder.start, end, millis(now)))
                .map(|(&id, &time)| (time, id))
                .collect();
            *copy = Copy { data, times };
            if new.is_empty() {
                continue;
            }
            new.sort_unstable();
            let Some(names) = self.names(steam, recording.appid) else {
                recording.broken = true;
                return;
            };
            let footage = end.and_then(|_| {
                let path = self.root_of(&folder)?.join("video").join(&folder.name).join("session.mpd");
                let manifest = std::fs::read_to_string(path).ok()?;
                footage_end_ms(&manifest)
            });
            let footage = footage.unwrap_or_else(|| end.unwrap_or(millis(now)).saturating_sub(folder.start));
            for (unlocked, id) in new {
                let Some(Achievement { name, title }) = names.get(&id) else { continue };
                let time = (unlocked * 1000).saturating_sub(folder.start);
                log::info!("achievement unlocked: {title}");
                self.write(&folder, &Entry::achievement(time, name, title), footage);
            }
        }
    }

    fn names(&self, steam: &Path, appid: u32) -> Option<HashMap<Id, Achievement>> {
        let file = steam.join(format!("appcache/stats/UserGameStatsSchema_{appid}.bin"));
        let language = (self.language)().unwrap_or_else(|| "english".into());
        let names = std::fs::read(&file).ok().and_then(|data| achievements::schema(&data, &language));
        if names.is_none() {
            log::warn!("can't read {}: no achievement Markers", file.display());
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::info::{Info, folder_name};
    use std::path::{Path, PathBuf};
    use time::OffsetDateTime;

    const START: u64 = 1_800_000_000;
    const APPID: u32 = 4_000_001;

    fn at(secs: f64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs_f64(START as f64 + secs)
    }

    #[test]
    fn an_unlock_counts_from_the_recordings_start_until_five_minutes_after_its_end() {
        let start = START * 1000 + 500;
        let end = start + 60_000;
        let counts = |unlocked: u64, stopped, now: u64| counts(unlocked, start, stopped, now);
        // the unlock's second is the start's
        assert!(counts(START, None, start + 1000));
        assert!(!counts(START - 1, None, start + 1000));
        assert!(counts(START + 30, Some(end), end + 300_000));
        assert!(!counts(START + 30, Some(end), end + 300_001), "appeared too late");
        assert!(!counts(START + 61, Some(end), end + 1000), "unlocked after the end");
    }

    /// A Recording folder as the writer makes it, starting `start` seconds after [`START`].
    fn recording(root: &Path, start: f64) -> PathBuf {
        let start = OffsetDateTime::from(at(start));
        let folder = root.join("video").join(folder_name(APPID, start));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("nightcap.json"), Info::new("0.1.0", APPID, "G", start, 1).to_json()).unwrap();
        folder
    }

    fn entries(root: &Path, folder: &Path) -> Vec<serde_json::Value> {
        let name = folder.file_name().unwrap().to_str().unwrap().strip_prefix("bg_").unwrap().replacen('_', "", 1);
        let text = std::fs::read_to_string(root.join(format!("timelines/timeline_{name}.json"))).unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        json["entries"].as_array().cloned().unwrap_or_default()
    }

    /// Steam's folder with the fixture's schema, and a stats file unlocking `(bit, at)` of stat 1.
    fn stats(steam: &Path, unlocked: &[(u32, u64)]) {
        let dir = steam.join("appcache/stats");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("UserGameStatsSchema_{APPID}.bin")),
            include_bytes!("../../tests/fixtures/UserGameStatsSchema_418650.bin"),
        )
        .unwrap();
        let mut data = b"\x00cache\0\x001\0\x00AchievementTimes\0".to_vec();
        for (bit, time) in unlocked {
            data.push(2);
            data.extend_from_slice(format!("{bit}\0").as_bytes());
            data.extend_from_slice(&(*time as u32).to_le_bytes());
        }
        data.extend_from_slice(&[8, 8, 8, 8]);
        std::fs::write(dir.join(format!("UserGameStats_1_{APPID}.bin")), data).unwrap();
    }

    fn markers(root: &Path, steam: &Path) -> Markers {
        Markers::new(root.into(), Some(steam.into()), "english".into())
    }

    #[test]
    fn a_press_marks_the_running_recording_and_is_ignored_without_one() {
        let (root, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let m = markers(root.path(), steam.path());
        assert!(!m.press(at(1.0)));
        assert!(!root.path().join("timelines").exists());
        m.recording_started(APPID, at(0.0));
        assert!(!m.press(at(1.0)), "no first frame yet");
        let folder = recording(root.path(), 0.25);
        assert!(m.press(at(2.4)));
        m.recording_ended(at(10.0));
        assert!(!m.press(at(11.0)));
        let entries = entries(root.path(), &folder);
        assert_eq!(entries, [serde_json::json!({"time": "2150", "type": "usermarker"})]);
    }

    #[test]
    fn an_older_recording_of_the_game_isnt_marked() {
        let (root, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        recording(root.path(), -600.0);
        let m = markers(root.path(), steam.path());
        m.recording_started(APPID, at(0.0));
        assert!(!m.press(at(1.0)));
    }

    #[test]
    fn new_unlocks_become_markers_at_their_time_until_five_minutes_after_the_recording() {
        let (root, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // unlocked before this Recording, and there when it starts
        stats(steam.path(), &[(0, START - 3600)]);
        let m = markers(root.path(), steam.path());
        m.recording_started(APPID, at(0.0));
        let folder = recording(root.path(), 0.5);
        m.poll(at(1.0));
        assert!(entries(root.path(), &folder).is_empty());
        // one in the Recording; one the server backfills from before it
        stats(steam.path(), &[(0, START - 3600), (1, START + 20), (2, START - 60)]);
        m.poll(at(21.0));
        let first = serde_json::json!(
            {"time": "19500", "type": "achievement", "achievement_name": "ACH_1", "title": "name 1 (english)"}
        );
        assert_eq!(entries(root.path(), &folder), [first]);
        m.recording_ended(at(60.0));
        stats(steam.path(), &[(0, START - 3600), (1, START + 20), (2, START + 30)]);
        m.poll(at(180.0));
        let times: Vec<_> = entries(root.path(), &folder).iter().map(|e| e["time"].clone()).collect();
        assert_eq!(times, ["19500", "29500"]);
        // too late
        stats(steam.path(), &[(0, START + 40), (1, START + 20), (2, START + 30)]);
        m.poll(at(361.0));
        assert_eq!(entries(root.path(), &folder).len(), 2);
    }

    #[test]
    fn a_recording_that_takes_over_ends_the_one_before() {
        let (root, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        stats(steam.path(), &[]);
        let m = markers(root.path(), steam.path());
        m.recording_started(APPID, at(0.0));
        let first = recording(root.path(), 0.0);
        m.poll(at(1.0));
        // the Game window has a new size: the same run goes on in a new Recording
        let second = recording(root.path(), 30.0);
        m.recording_started(APPID, at(30.1));
        stats(steam.path(), &[(1, START + 40)]);
        m.poll(at(41.0));
        assert!(entries(root.path(), &first).is_empty(), "unlocked after its end");
        let times: Vec<_> = entries(root.path(), &second).iter().map(|e| e["time"].clone()).collect();
        assert_eq!(times, ["10000"]);
    }

    #[test]
    fn an_unparseable_stats_file_stops_achievement_markers() {
        let (root, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        stats(steam.path(), &[]);
        let m = markers(root.path(), steam.path());
        m.recording_started(APPID, at(0.0));
        let folder = recording(root.path(), 0.0);
        let file = steam.path().join(format!("appcache/stats/UserGameStats_1_{APPID}.bin"));
        std::fs::write(&file, b"nonsense").unwrap();
        m.poll(at(2.0));
        m.poll(at(3.0));
        stats(steam.path(), &[(1, START + 2)]);
        m.poll(at(4.0));
        assert!(entries(root.path(), &folder).is_empty());
        assert!(m.press(at(5.0)), "the hotkey still works");
    }

    #[test]
    fn a_shortcut_gets_no_achievement_markers() {
        assert_eq!(stats_files(Path::new("/x"), 0x8000_0001), Vec::<PathBuf>::new());
    }
}
