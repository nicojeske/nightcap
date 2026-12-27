//! Makes a Recording whose writer died (a killed worker, a crash, a power cut) a finished one: the chunks
//! all six streams have stay, `session.mpd` is written for them, and the rest goes. `docs/format.md`
//! describes the folder.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use ffmpeg_next as ffmpeg;

use super::codecs::video_codecs;
use super::mpd::{CHUNK_MS, Manifest, VideoRepresentation};
use super::writer::write_atomically;

const STREAMS: usize = 6;
/// Nightcap records at this rate (`docs/format.md`).
const FPS: u64 = 60;

/// Repairs every Recording under `root` that was never finished, but `skip`, which a worker is writing into.
/// The Buffer calls this (`Buffer::repair`).
pub fn repair_unfinished(root: &Path, skip: Option<&Path>) {
    let Ok(folders) = fs::read_dir(root.join("video")) else { return };
    for folder in folders.flatten().map(|f| f.path()) {
        if Some(folder.as_path()) != skip && folder.is_dir() && is_recording(&folder) && unfinished(&folder) {
            match repair(&folder) {
                Ok(true) => log::info!("repaired the unfinished Recording {}", folder.display()),
                Ok(false) => log::info!("removed {}: it had no footage", folder.display()),
                Err(e) => log::error!("can't repair {}: {e:#}", folder.display()),
            }
        }
    }
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|e| e.file_name().into_string().ok()).collect()
}

/// Nightcap's own: named like a Recording, with `nightcap.json` or nothing but what was being written.
fn is_recording(folder: &Path) -> bool {
    let name = folder.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = name.split('_').collect();
    let named = matches!(parts[..], ["bg", appid, day, time]
        if digits(appid, appid.len().max(1)) && digits(day, 8) && digits(time, 6));
    named && (folder.join("nightcap.json").exists() || names(folder).iter().all(|n| n.ends_with(".tmp")))
}

fn unfinished(folder: &Path) -> bool {
    !folder.join("session.mpd").exists() || names(folder).iter().any(|n| n.ends_with(".tmp") || n.starts_with('.'))
}

/// `<root>/timelines/timeline_<appid><YYYYMMDD_HHMMSS>.json` of `<root>/video/bg_<appid>_<YYYYMMDD_HHMMSS>`.
fn timeline_of(folder: &Path) -> Option<PathBuf> {
    let name = folder.file_name()?.to_str()?.strip_prefix("bg_")?.replacen('_', "", 1);
    Some(folder.parent()?.parent()?.join("timelines").join(format!("timeline_{name}.json")))
}

fn chunk_name(stream: usize, number: u32) -> String {
    format!("chunk-stream{stream}-{number:05}.m4s")
}

/// `(stream, number)` of a chunk's file name.
fn parse_chunk(name: &str) -> Option<(usize, u32)> {
    let (stream, number) = name.strip_prefix("chunk-stream")?.strip_suffix(".m4s")?.split_once('-')?;
    Some((stream.parse().ok()?, number.parse().ok()?))
}

/// False if there was no footage and the folder is gone.
fn repair(folder: &Path) -> Result<bool> {
    let names = names(folder);
    let chunks: BTreeSet<(usize, u32)> = names.iter().filter_map(|n| parse_chunk(n)).collect();
    // the oldest chunk on disk: not 1 once the Buffer has trimmed
    let first = chunks.iter().filter(|c| c.0 == 0).map(|c| c.1).min().unwrap_or(1);
    let complete = (0..STREAMS).all(|k| folder.join(format!("init-stream{k}.m4s")).exists());
    let count = (first..).take_while(|&n| complete && (0..STREAMS).all(|k| chunks.contains(&(k, n)))).count() as u32;
    if count == 0 {
        fs::remove_dir_all(folder).context("removing it")?;
        // its Markers go with it
        if let Some(timeline) = timeline_of(folder) {
            let _ = fs::remove_file(timeline);
        }
        return Ok(false);
    }
    for name in &names {
        let beyond = parse_chunk(name).is_some_and(|(_, n)| n < first || n >= first + count);
        if beyond || name.ends_with(".tmp") || name.starts_with('.') {
            fs::remove_file(folder.join(name)).with_context(|| format!("removing {name}"))?;
        }
    }
    write_manifest(folder, first, count)?;
    Ok(true)
}

fn write_manifest(folder: &Path, first: u32, count: u32) -> Result<()> {
    let init = fs::read(folder.join("init-stream0.m4s")).context("reading the video's init segment")?;
    let codecs = video_codecs(&init).context("the video's init segment names no codec")?;
    let last = fs::read(folder.join(chunk_name(0, first + count - 1))).context("reading the last chunk")?;
    let (width, height, frames) = probe(folder, &init, &last).context("reading the last chunk")?;
    let old = fs::read_to_string(folder.join("session.mpd")).ok();
    let bandwidth = old.as_deref().and_then(bandwidth).or_else(|| target_bitrate(folder));
    // neither says: what the last chunk weighs
    let bandwidth = bandwidth.unwrap_or(last.len() as u64 * 8 * 1000 / CHUNK_MS);
    let manifest = Manifest {
        start_number: first,
        duration_ms: u64::from(count - 1) * CHUNK_MS + (frames * 1000 / FPS).min(CHUNK_MS),
        video: VideoRepresentation { codecs, bandwidth, width, height },
    };
    write_atomically(&folder.join("session.mpd"), manifest.render())
}

/// The video's target bit rate, as `nightcap.json` has it.
fn target_bitrate(folder: &Path) -> Option<u64> {
    let text = fs::read_to_string(folder.join("nightcap.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?.get("videoBitrate")?.as_u64()
}

/// The video's target bit rate, as the manifest of the running Recording had it.
fn bandwidth(mpd: &str) -> Option<u64> {
    mpd.split_once("bandwidth=\"")?.1.split('"').next()?.parse().ok()
}

/// The picture's size and the number of frames of a video chunk behind its init segment.
fn probe(folder: &Path, init: &[u8], chunk: &[u8]) -> Result<(u32, u32, u64)> {
    ffmpeg::init()?;
    let whole: PathBuf = folder.join(".repair.mp4");
    let mut file = fs::File::create(&whole)?;
    file.write_all(init)?;
    file.write_all(chunk)?;
    drop(file);
    let read = || -> Result<(u32, u32, u64)> {
        let mut input = ffmpeg::format::input(&whole)?;
        let stream = input.streams().best(ffmpeg::media::Type::Video).context("no video")?;
        let (parameters, index) = (stream.parameters(), stream.index());
        // SAFETY: the parameters live as long as `parameters`
        let (width, height) = unsafe { ((*parameters.as_ptr()).width, (*parameters.as_ptr()).height) };
        let frames = input.packets().filter(|(s, _)| s.index() == index).count() as u64;
        Ok((width as u32, height as u32, frames))
    };
    let result = read();
    fs::remove_file(&whole)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::writer::tests::record;

    /// A finished 9.5 s Recording: four chunks, the last of 0.5 s.
    fn finished(root: &Path) -> PathBuf {
        record(root, 9.5, 0.0, |_| {})
    }

    fn files(folder: &Path) -> Vec<String> {
        let mut names = names(folder);
        names.sort();
        names
    }

    fn mpd(folder: &Path) -> String {
        fs::read_to_string(folder.join("session.mpd")).unwrap()
    }

    #[test]
    fn a_recording_cut_off_keeps_the_chunks_all_streams_have() {
        let dir = tempfile::tempdir().unwrap();
        let folder = finished(dir.path());
        let whole = files(&folder);
        let bandwidth = bandwidth(&mpd(&folder));
        fs::remove_file(folder.join(chunk_name(3, 4))).unwrap();
        fs::write(folder.join("chunk-stream0-00005.m4s.tmp"), "half").unwrap();
        fs::write(folder.join(".muxer.mpd"), "the muxer's").unwrap();

        repair_unfinished(dir.path(), None);

        let kept: Vec<_> = whole.into_iter().filter(|n| parse_chunk(n).is_none_or(|(_, n)| n < 4)).collect();
        assert_eq!(files(&folder), kept);
        let mpd = mpd(&folder);
        assert!(mpd.contains("mediaPresentationDuration=\"PT9.0S\""), "{mpd}");
        assert!(mpd.contains("startNumber=\"1\""), "{mpd}");
        assert!(mpd.contains("width=\"320\" height=\"240\""), "{mpd}");
        assert!(mpd.contains("codecs=\"hev1."), "{mpd}");
        assert_eq!(super::bandwidth(&mpd), bandwidth);
    }

    #[test]
    fn a_missing_manifest_is_written_with_the_last_chunks_real_length() {
        let dir = tempfile::tempdir().unwrap();
        let folder = finished(dir.path());
        let target = bandwidth(&mpd(&folder));
        fs::remove_file(folder.join("session.mpd")).unwrap();
        repair_unfinished(dir.path(), None);
        assert!(mpd(&folder).contains("mediaPresentationDuration=\"PT9.5S\""), "{}", mpd(&folder));
        // the target bit rate, not what the last chunk happens to weigh
        assert_eq!(bandwidth(&mpd(&folder)), target);
    }

    #[test]
    fn a_trimmed_recording_keeps_its_chunk_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let folder = finished(dir.path());
        for k in 0..6 {
            fs::remove_file(folder.join(chunk_name(k, 1))).unwrap();
        }
        fs::remove_file(folder.join("session.mpd")).unwrap();
        repair_unfinished(dir.path(), None);
        let mpd = mpd(&folder);
        assert!(mpd.contains("startNumber=\"2\"") && mpd.contains("<Period id=\"0\" start=\"PT3.0S\">"), "{mpd}");
        assert!(mpd.contains("mediaPresentationDuration=\"PT6.5S\""), "{mpd}");
    }

    #[test]
    fn a_finished_recording_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = finished(dir.path());
        fs::write(folder.join("session.mpd"), "as it is").unwrap();
        repair_unfinished(dir.path(), None);
        assert_eq!(mpd(&folder), "as it is");
    }

    #[test]
    fn a_recording_without_footage_is_removed_with_its_markers() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("video/bg_7_20261227_193005");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("nightcap.json"), "{}").unwrap();
        fs::write(folder.join("chunk-stream0-00001.m4s.tmp"), "half").unwrap();
        let timeline = dir.path().join("timelines/timeline_720261227_193005.json");
        fs::create_dir_all(timeline.parent().unwrap()).unwrap();
        fs::write(&timeline, "{}").unwrap();
        // not Nightcap's: left as it is
        let other = dir.path().join("video/bg_7_20261227_193006");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("holiday.mp4"), "mine").unwrap();

        repair_unfinished(dir.path(), None);

        assert!(!folder.exists() && !timeline.exists());
        assert!(other.join("holiday.mp4").exists());
    }
}
