//! The Recordings in a root as the Buffer handles them: reading what's there, trimming the oldest segments,
//! and repairing what a crash left. Only folders Nightcap wrote (with a `nightcap.json`) are touched.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context as _, Result};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, PrimitiveDateTime, macros::format_description};

use super::policy::Segment;
use crate::markers::timeline;
use crate::recording::codecs::{video_codecs, video_size};
use crate::recording::mpd::{CHUNK_MS, Manifest, VideoRepresentation};
use crate::recording::writer::write_atomically;

const STREAMS: usize = 6;

/// One Recording's folder, as read from disk.
#[derive(Clone, Debug)]
pub struct Recording {
    pub root: PathBuf,
    /// `bg_<appid>_<YYYYMMDD_HHMMSS>`.
    pub name: String,
    pub appid: u32,
    pub game: String,
    /// The folder name's time, Unix seconds.
    pub start: i64,
    /// Chunk number: the streams that have it (a bit each) and their bytes together.
    pub chunks: BTreeMap<u32, (u8, u64)>,
    /// Where the footage ends, milliseconds from the Recording's start, as `session.mpd` says.
    end_ms: Option<u64>,
    /// The first chunk `session.mpd` names.
    start_number: Option<u32>,
}

impl Recording {
    pub fn folder(&self) -> PathBuf {
        self.root.join("video").join(&self.name)
    }

    /// `session.mpd` still names chunks that are gone.
    pub fn manifest_is_behind(&self) -> bool {
        self.start_number.zip(self.chunks.keys().next()).is_some_and(|(named, &first)| named < first)
    }

    /// The segments in order, oldest first. Of the running Recording only those all six streams have
    /// finished.
    pub fn segments(&self, running: bool) -> Vec<(u32, Segment)> {
        let all = (1 << STREAMS) - 1;
        let last = self.chunks.keys().next_back().copied().unwrap_or(0);
        self.chunks
            .iter()
            .filter(|(_, (streams, _))| !running || *streams == all)
            .map(|(&n, &(_, bytes))| {
                // only the last chunk of a finished Recording may be shorter
                let ms = match self.end_ms {
                    Some(end) if n == last && !running => {
                        end.saturating_sub(u64::from(n - 1) * CHUNK_MS).clamp(1, CHUNK_MS)
                    }
                    _ => CHUNK_MS,
                };
                (n, Segment { ms, bytes })
            })
            .collect()
    }
}

/// `bg_<appid>_<YYYYMMDD_HHMMSS>`, split: the appid and the time in Unix seconds.
fn parse_name(name: &str) -> Option<(u32, i64)> {
    let (appid, stamp) = name.strip_prefix("bg_")?.split_once('_')?;
    let format = format_description!("[year][month][day]_[hour][minute][second]");
    let start = PrimitiveDateTime::parse(stamp, &format).ok()?.assume_utc().unix_timestamp();
    Some((appid.parse().ok()?, start))
}

/// `chunk-stream<K>-<NNNNN>.m4s`.
fn parse_chunk(name: &str) -> Option<(usize, u32)> {
    let (stream, number) = name.strip_prefix("chunk-stream")?.strip_suffix(".m4s")?.split_once('-')?;
    let stream = stream.parse().ok().filter(|&k: &usize| k < STREAMS)?;
    Some((stream, number.parse().ok().filter(|&n: &u32| n > 0)?))
}

/// Reads the Recording in `root/video/<name>`; None if it isn't one of Nightcap's.
pub fn read(root: &Path, name: &str) -> Option<Recording> {
    let (appid, start) = parse_name(name)?;
    let folder = root.join("video").join(name);
    let info: serde_json::Value = serde_json::from_slice(&fs::read(folder.join("nightcap.json")).ok()?).ok()?;
    let game = info["game"].as_str().map_or_else(|| format!("Game {appid}"), str::to_owned);
    let mut chunks: BTreeMap<u32, (u8, u64)> = BTreeMap::new();
    for entry in fs::read_dir(&folder).ok()?.flatten() {
        if let Some((stream, number)) = entry.file_name().to_str().and_then(parse_chunk) {
            let chunk = chunks.entry(number).or_default();
            chunk.0 |= 1 << stream;
            chunk.1 += entry.metadata().map_or(0, |m| m.len());
        }
    }
    let manifest = fs::read_to_string(folder.join("session.mpd")).ok().and_then(|m| Manifest::parse(&m));
    let start_number = manifest.as_ref().map(|m| m.start_number);
    let end_ms = manifest.map(|m| u64::from(m.start_number.max(1) - 1) * CHUNK_MS + m.duration_ms);
    Some(Recording { root: root.into(), name: name.into(), appid, game, start, chunks, end_ms, start_number })
}

/// When the folder last changed: the same means the same chunks.
pub fn changed(root: &Path, name: &str) -> Option<SystemTime> {
    fs::metadata(root.join("video").join(name)).and_then(|m| m.modified()).ok()
}

/// The names of the folders under `root/video` that look like Recordings.
pub fn names(root: &Path) -> Vec<String> {
    let entries = fs::read_dir(root.join("video")).into_iter().flatten().flatten();
    entries.filter_map(|e| e.file_name().into_string().ok()).filter(|n| parse_name(n).is_some()).collect()
}

/// The first chunk of the Recording `recording` started when (from its `nightcap.json`), if it says.
pub fn started(folder: &Path) -> Option<OffsetDateTime> {
    let info: serde_json::Value = serde_json::from_slice(&fs::read(folder.join("nightcap.json")).ok()?).ok()?;
    OffsetDateTime::parse(info["start"].as_str()?, &Rfc3339).ok()
}

/// Deletes the oldest `count` segments of `recording` (all six streams of each), with the Markers in them.
/// A finished Recording's manifest is rewritten, and with its last segment its folder goes; the running
/// one's manifest is its worker's. Stops at the first file that can't be deleted, so there is never a gap.
pub fn trim(recording: &Recording, count: usize, running: bool) -> Result<()> {
    let folder = recording.folder();
    let numbers: Vec<u32> = recording.segments(running).iter().map(|s| s.0).collect();
    let (gone, left) = numbers.split_at(count.min(numbers.len()));
    let mut deleted = Ok(());
    'segments: for &n in gone {
        for k in 0..STREAMS {
            if let Err(e) = remove(&folder.join(format!("chunk-stream{k}-{n:05}.m4s"))) {
                deleted = Err(e);
                break 'segments;
            }
        }
    }
    deleted?;
    if left.is_empty() && !running {
        return delete(recording);
    }
    let Some(&first) = left.first() else { return Ok(()) };
    let from = u64::from(first - 1) * CHUNK_MS;
    timeline::trim(&recording.root, &recording.name, from)?;
    if !running && let Some(mut manifest) = read_manifest(&folder) {
        let end = u64::from(manifest.start_number - 1) * CHUNK_MS + manifest.duration_ms;
        manifest.start_number = first;
        manifest.duration_ms = end.saturating_sub(from);
        write_atomically(&folder.join("session.mpd"), manifest.render())?;
    }
    Ok(())
}

/// Removes a Recording's folder and its timeline file.
pub fn delete(recording: &Recording) -> Result<()> {
    timeline::remove(&recording.root, &recording.name);
    let folder = recording.folder();
    fs::remove_dir_all(&folder).with_context(|| format!("removing {}", folder.display()))
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", path.display())),
        _ => Ok(()),
    }
}

fn read_manifest(folder: &Path) -> Option<Manifest> {
    Manifest::parse(&fs::read_to_string(folder.join("session.mpd")).ok()?)
}

/// Puts a Recording that nothing writes into order, as a crash may have left it: temporary files and
/// scratch manifests go, as do chunks some streams lack (and any before a gap), and `session.mpd` is rewritten
/// if it doesn't say what is on disk. A Recording without a whole segment is removed.
pub fn repair(root: &Path, name: &str) -> Result<()> {
    let folder = root.join("video").join(name);
    if !folder.join("nightcap.json").exists() {
        return Ok(());
    }
    for entry in fs::read_dir(&folder)?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if file.starts_with('.') || file.ends_with(".tmp") {
            remove(&entry.path())?;
        }
    }
    let Some(recording) = read(root, name) else { return Ok(()) };
    let whole: Vec<u32> = recording.segments(true).iter().map(|s| s.0).collect();
    // the newest run of whole segments without a gap
    let kept = whole.iter().rev().zip(0..).take_while(|&(&n, back)| Some(n + back) == whole.last().copied()).count();
    let kept = &whole[whole.len() - kept..];
    let (Some(&first), Some(&last)) = (kept.first(), kept.last()) else { return delete(&recording) };
    for &n in recording.chunks.keys().filter(|&&n| n < first || n > last) {
        for k in 0..STREAMS {
            remove(&folder.join(format!("chunk-stream{k}-{n:05}.m4s")))?;
        }
    }
    let (from, to) = (u64::from(first - 1) * CHUNK_MS, u64::from(last) * CHUNK_MS);
    timeline::trim(root, name, from)?;
    let manifest = read_manifest(&folder);
    // where the manifest says the footage ends, if that is within the last chunk: it knows a short one
    let end = manifest
        .as_ref()
        .map(|m| u64::from(m.start_number.max(1) - 1) * CHUNK_MS + m.duration_ms)
        .filter(|&end| end > to - CHUNK_MS && end <= to);
    if end.is_some() && manifest.as_ref().is_some_and(|m| m.start_number == first) {
        return Ok(());
    }
    let video = match manifest {
        Some(m) => m.video,
        None => video_of(&folder, first, last)?,
    };
    log::info!("repairing the manifest of {name}");
    let manifest = Manifest { start_number: first, duration_ms: end.unwrap_or(to) - from, video };
    write_atomically(&folder.join("session.mpd"), manifest.render())
}

/// What the manifest says of the video, for a Recording that has none yet.
fn video_of(folder: &Path, first: u32, last: u32) -> Result<VideoRepresentation> {
    let init = fs::read(folder.join("init-stream0.m4s")).context("reading the video's init segment")?;
    let codecs = video_codecs(&init).context("the video's init segment names no codec")?;
    let (width, height) = video_size(&init).context("the video's init segment names no size")?;
    let size = |n| fs::metadata(folder.join(format!("chunk-stream0-{n:05}.m4s"))).map_or(0, |m| m.len());
    // the chunks say what bit rate it was, near enough
    let bytes: u64 = (first..=last).map(size).sum();
    let bandwidth = bytes * 8000 / (u64::from(last - first + 1) * CHUNK_MS);
    Ok(VideoRepresentation { codecs, bandwidth, width, height })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::markers::timeline::Entry;
    use crate::recording::info::{Info, folder_name};
    use time::macros::datetime;

    pub(crate) fn manifest(start_number: u32, duration_ms: u64) -> Manifest {
        let video = VideoRepresentation { codecs: "hev1.1.6.L123.B0".into(), bandwidth: 1, width: 64, height: 64 };
        Manifest { start_number, duration_ms, video }
    }

    /// A finished Recording under `root` as the writer makes it: `ms` of footage, each stream's chunk
    /// `bytes` long, started `minute` minutes past 19:00 on 2026-12-27. Returns its name.
    pub(crate) fn make(root: &Path, appid: u32, minute: u8, ms: u64, bytes: usize) -> String {
        let start = datetime!(2026-12-27 19:00 UTC) + time::Duration::minutes(minute.into());
        let name = folder_name(appid, start);
        let folder = root.join("video").join(&name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("nightcap.json"), Info::new("0.1.0", appid, "A Game", start, 1).to_json()).unwrap();
        for k in 0..6 {
            fs::write(folder.join(format!("init-stream{k}.m4s")), "init").unwrap();
            for n in 1..=ms.div_ceil(CHUNK_MS) {
                fs::write(folder.join(format!("chunk-stream{k}-{n:05}.m4s")), vec![0; bytes]).unwrap();
            }
        }
        fs::write(folder.join("session.mpd"), manifest(1, ms).render()).unwrap();
        name
    }

    pub(crate) fn files(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn chunk_numbers(folder: &Path, stream: usize) -> Vec<u32> {
        files(folder).iter().filter_map(|f| parse_chunk(f)).filter(|c| c.0 == stream).map(|c| c.1).collect()
    }

    fn read_of(root: &Path, name: &str) -> Manifest {
        read_manifest(&root.join("video").join(name)).unwrap()
    }

    #[test]
    fn a_recording_is_read_with_its_last_segments_length() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 7500, 10);
        let r = read(dir.path(), &name).unwrap();
        assert_eq!((r.appid, r.game.as_str()), (7, "A Game"));
        let segments: Vec<_> = r.segments(false).into_iter().map(|(n, s)| (n, s.ms, s.bytes)).collect();
        assert_eq!(segments, [(1, 3000, 60), (2, 3000, 60), (3, 1500, 60)]);
        fs::create_dir_all(dir.path().join("video/bg_1_20260101_000000")).unwrap();
        assert!(read(dir.path(), "bg_1_20260101_000000").is_none(), "not Nightcap's");
    }

    #[test]
    fn trimming_takes_all_six_streams_and_rewrites_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 7500, 10);
        timeline::add(dir.path(), &name, 0, &Entry::hotkey(2000), 7500).unwrap();
        timeline::add(dir.path(), &name, 0, &Entry::hotkey(4000), 7500).unwrap();
        trim(&read(dir.path(), &name).unwrap(), 1, false).unwrap();
        let folder = dir.path().join("video").join(&name);
        for k in 0..6 {
            assert_eq!(chunk_numbers(&folder, k), [2, 3]);
            assert!(folder.join(format!("init-stream{k}.m4s")).exists());
        }
        let m = read_of(dir.path(), &name);
        assert_eq!((m.start_number, m.duration_ms), (2, 4500));
        let timeline = fs::read_to_string(
            dir.path().join("timelines").join(format!("timeline_7{}.json", name.strip_prefix("bg_7_").unwrap())),
        )
        .unwrap();
        assert!(!timeline.contains("\"2000\"") && timeline.contains("\"4000\""), "{timeline}");
    }

    #[test]
    fn the_folder_and_its_timeline_go_with_the_last_segment() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 6000, 10);
        timeline::add(dir.path(), &name, 0, &Entry::hotkey(2000), 6000).unwrap();
        trim(&read(dir.path(), &name).unwrap(), 2, false).unwrap();
        assert!(!dir.path().join("video").join(&name).exists());
        assert!(files(&dir.path().join("timelines")).is_empty());
    }

    #[test]
    fn the_running_recordings_manifest_is_its_workers() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 9000, 10);
        let folder = dir.path().join("video").join(&name);
        // the newest chunk is in one stream only so far
        fs::write(folder.join("chunk-stream0-00004.m4s"), "x").unwrap();
        let r = read(dir.path(), &name).unwrap();
        assert_eq!(r.segments(true).len(), 3);
        trim(&r, 1, true).unwrap();
        assert_eq!(chunk_numbers(&folder, 0), [2, 3, 4]);
        assert_eq!(read_of(dir.path(), &name).start_number, 1);
    }

    #[test]
    fn a_crashed_recording_is_repaired_from_its_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 9000, 10);
        let folder = dir.path().join("video").join(&name);
        // the manifest is a chunk behind, a chunk was half written, one stream was ahead, and a trim had
        // taken only some streams of segment 1
        fs::write(folder.join("session.mpd"), manifest(1, 6000).render()).unwrap();
        fs::write(folder.join("chunk-stream0-00004.m4s"), "x").unwrap();
        fs::write(folder.join("chunk-stream1-00005.m4s.tmp"), "x").unwrap();
        fs::write(folder.join("session.mpd.tmp"), "x").unwrap();
        fs::write(folder.join(".muxer.mpd"), "x").unwrap();
        fs::remove_file(folder.join("chunk-stream0-00001.m4s")).unwrap();
        repair(dir.path(), &name).unwrap();
        for k in 0..6 {
            assert_eq!(chunk_numbers(&folder, k), [2, 3]);
        }
        assert!(!files(&folder).iter().any(|f| f.ends_with(".tmp") || f.starts_with('.')), "{:?}", files(&folder));
        let m = read_of(dir.path(), &name);
        assert_eq!((m.start_number, m.duration_ms), (2, 6000));
    }

    #[test]
    fn a_finished_recording_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 7500, 10);
        let path = dir.path().join("video").join(&name).join("session.mpd");
        let before = fs::read_to_string(&path).unwrap();
        repair(dir.path(), &name).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn a_recording_without_a_whole_segment_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let name = make(dir.path(), 7, 0, 3000, 10);
        let folder = dir.path().join("video").join(&name);
        fs::remove_file(folder.join("chunk-stream5-00001.m4s")).unwrap();
        repair(dir.path(), &name).unwrap();
        assert!(!folder.exists());
    }
}
