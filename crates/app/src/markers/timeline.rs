//! A Recording's timeline file (`docs/format.md`): its Markers, rewritten after each one.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::recording::writer::write_atomically;

/// One Marker, its `time` in milliseconds since the Recording's start.
pub struct Entry(Value);

impl Entry {
    /// From the Marker hotkey.
    pub fn hotkey(time: u64) -> Entry {
        Entry(json!({"time": time.to_string(), "type": "usermarker"}))
    }

    /// An unlocked achievement, by Steam's API name and its display name.
    pub fn achievement(time: u64, name: &str, title: &str) -> Entry {
        Entry(json!({"time": time.to_string(), "type": "achievement", "achievement_name": name, "title": title}))
    }
}

/// Puts `entry` into the timeline of the Recording in `video/<folder>`, which started at `recorded` (Unix
/// seconds) and whose footage ends `end` milliseconds later. Returns the file.
pub fn add(root: &Path, folder: &str, recorded: u64, entry: &Entry, end: u64) -> Result<PathBuf> {
    let (appid, stamp) =
        folder.strip_prefix("bg_").and_then(|f| f.split_once('_')).context("not a Recording's folder")?;
    let dir = root.join("timelines");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("timeline_{appid}{stamp}.json"));
    let mut entries = match std::fs::read(&path) {
        Ok(data) => {
            let file: Value = serde_json::from_slice(&data).with_context(|| format!("reading {}", path.display()))?;
            file["entries"].as_array().cloned().unwrap_or_default()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    entries.push(entry.0.clone());
    let time = |e: &Value| e["time"].as_str().and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
    let end = entries.iter().map(time).fold(end, u64::max);
    let file = json!({
        "daterecorded": recorded.to_string(),
        "starttime": "0",
        "entries": entries,
        "endtime": end.to_string(),
    });
    write_atomically(&path, format!("{file}\n"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::test_contract::example;

    fn read(path: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn writes_the_contracts_example() {
        let dir = tempfile::tempdir().unwrap();
        let folder = "bg_4000001_20261227_193005";
        let hotkey = Entry::hotkey(2150);
        let achievement = Entry::achievement(3880, "ACH_FIRST_WIN", "First Win");
        add(dir.path(), folder, 1_798_399_805, &hotkey, 3000).unwrap();
        let path = add(dir.path(), folder, 1_798_399_805, &achievement, 5500).unwrap();
        assert_eq!(path, dir.path().join("timelines/timeline_400000120261227_193005.json"));
        let theirs: serde_json::Value =
            serde_json::from_str(&example("`timeline_400000120261227_193005.json`:", "json")).unwrap();
        assert_eq!(read(&path), theirs);
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn the_end_is_never_before_a_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = add(dir.path(), "bg_7_20270101_000000", 0, &Entry::hotkey(900), 100).unwrap();
        assert_eq!(read(&path)["endtime"], "900");
    }
}
