//! Changing the root: the footage is moved to the new one (finished Recordings, one at a time, copied and then
//! deleted) or discarded. The running Recording finishes where it is and moves when it has ended.

use crate::removal::human_size;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use anyhow::{Context as _, Result, bail};

use super::store::{self, Recording};
use super::{Buffer, MOVE_FAILED, Progress, disk, warning};
use crate::hub::Hub;
use crate::markers::timeline;
use crate::settings;

/// The folder a Recording is copied into before it gets its name: readers don't look at it.
const COPYING: &str = ".moving-";

impl Buffer {
    /// Makes `target` the root from now on. The footage goes there, or with `discard` is deleted.
    pub fn change_root(&self, hub: &Hub, target: &Path, discard: bool) -> Result<()> {
        let target = std::path::absolute(target)?;
        let (old, moving) = {
            let state = self.state();
            (state.root.clone(), state.moving_from.clone())
        };
        if target == old {
            return Ok(());
        }
        if moving.is_some() {
            bail!("the footage is still being moved: try again when that is done");
        }
        if target.starts_with(&old) || old.starts_with(&target) {
            bail!("the new folder can't be inside the old one, or hold it");
        }
        if self.steam_root.as_deref().is_some_and(|steam| target.starts_with(steam)) {
            bail!("Nightcap doesn't write into Steam's folder");
        }
        fs::create_dir_all(target.join("video")).with_context(|| format!("creating {}", target.display()))?;
        // says at once if it can't be written to
        let probe = target.join("video/.probe");
        fs::write(&probe, "").with_context(|| format!("writing to {}", target.display()))?;
        fs::remove_file(probe)?;
        let finished = self.finished(&old);
        if !discard && !disk::same_disk(&old, &target) {
            let bytes: u64 = finished.iter().map(size).sum();
            let free = (self.free)(&target).unwrap_or(u64::MAX);
            if free < bytes + self.floor {
                bail!(
                    "the footage ({}) doesn't fit there with 10 GB to spare ({} are free)",
                    human_size(bytes),
                    human_size(free)
                );
            }
        }
        settings::save_root(&self.settings, &target, Some(&old))?;
        {
            let mut state = self.state();
            state.root = target.clone();
            state.moving_from = Some(old);
            state.stuck = false;
        }
        self.write_pointer()?;
        log::info!("recording into {} now", target.display());
        hub.clear(MOVE_FAILED);
        if discard {
            let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
            for recording in finished {
                store::delete(&recording)?;
            }
        }
        self.sweep(hub);
        hub.changed();
        Ok(())
    }

    /// The Recordings in `root` that nothing writes.
    fn finished(&self, root: &Path) -> Vec<Recording> {
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (recordings, running) = self.scan(&mut cache);
        recordings.into_iter().filter(|r| r.root == root && running.as_deref() != Some(r.folder().as_path())).collect()
    }

    /// Moves what is left in the old root. Returns once nothing is left to do for now.
    pub fn move_on(&self, hub: &Hub) {
        let (from, to) = {
            let state = self.state();
            let Some(from) = state.moving_from.clone().filter(|_| !state.stuck && !state.missing) else { return };
            (from, state.root.clone())
        };
        // an unplugged disk: its footage waits
        if !from.join("video").is_dir() {
            return;
        }
        // newest first: the sweep trims the oldest
        let mut finished = self.finished(&from);
        finished.reverse();
        let total = finished.iter().map(size).sum();
        let mut done = 0;
        for recording in &finished {
            self.progress(hub, Some(Progress { done, total }));
            if let Err(e) = self.move_one(hub, recording, &to, Progress { done, total }) {
                log::error!("can't move {} to {}: {e:#}", recording.name, to.display());
                self.state().stuck = true;
                self.progress(hub, None);
                let body = format!(
                    "Nightcap couldn't move all footage from {} to {}: {e:#}. What is left stays where it is, \
                     and Nightcap tries again when it next starts.",
                    from.display(),
                    to.display()
                );
                hub.raise(warning(MOVE_FAILED, "Moving the Buffer stopped", body));
                return;
            }
            done += size(recording);
        }
        self.progress(hub, None);
        // the running Recording's worker may still write into the old root, now or after a resize
        if self.records_elsewhere_than(&to) {
            return;
        }
        let left = store::names(&from);
        if left.iter().any(|name| from.join("video").join(name).join("nightcap.json").exists()) {
            return;
        }
        // only what is empty goes, never the folder itself
        for dir in ["video", "timelines"] {
            let _ = fs::remove_dir(from.join(dir));
        }
        if let Err(e) = settings::save_root(&self.settings, &to, None) {
            log::error!("can't save the settings: {e:#}");
        }
        self.state().moving_from = None;
        log::info!("the footage is in {}", to.display());
        hub.changed();
    }

    fn records_elsewhere_than(&self, root: &Path) -> bool {
        let mut cache = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, running) = self.scan(&mut cache);
        self.state().running.is_some() && !running.is_some_and(|folder| folder.starts_with(root))
    }

    fn progress(&self, hub: &Hub, progress: Option<Progress>) {
        let changed = std::mem::replace(&mut self.state().progress, progress) != progress;
        if changed {
            hub.changed();
        }
    }

    fn move_one(&self, hub: &Hub, recording: &Recording, to: &Path, before: Progress) -> Result<()> {
        let source = recording.folder();
        let target = to.join("video").join(&recording.name);
        let part = to.join("video").join(format!("{COPYING}{}", recording.name));
        let renamed = disk::same_disk(&recording.root, to) && {
            let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
            fs::rename(&source, &target).is_ok()
        };
        if !renamed {
            if part.exists() {
                fs::remove_dir_all(&part)?;
            }
            fs::create_dir_all(&part).with_context(|| format!("creating {}", part.display()))?;
            let mut done = before.done;
            for file in newest_first(&source)? {
                match fs::copy(source.join(&file), part.join(&file)) {
                    Ok(bytes) => done += bytes,
                    // the sweep trimmed it
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e).with_context(|| format!("copying {}", recording.name)),
                }
                let done = done.min(before.total);
                self.progress(hub, Some(Progress { done, ..before }));
            }
        }
        let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        if !renamed {
            if !source.exists() {
                fs::remove_dir_all(&part)?;
                return Ok(());
            }
            fs::rename(&part, &target).with_context(|| format!("writing {}", target.display()))?;
        }
        move_timeline(&recording.root, to, &recording.name)?;
        if !renamed {
            fs::remove_dir_all(&source).with_context(|| format!("removing {}", source.display()))?;
        }
        // chunks trimmed while they were copied
        store::repair(to, &recording.name)
    }
}

fn size(recording: &Recording) -> u64 {
    recording.chunks.values().map(|c| c.1).sum()
}

/// A Recording folder's files, the newest chunks first: what a trim takes meanwhile is then at the end.
fn newest_first(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder)?.flatten().map(|e| e.file_name().into()).collect();
    let number = |f: &PathBuf| f.to_string_lossy().rsplit_once('-').map(|(_, n)| n.to_string()).unwrap_or_default();
    files.sort_by_key(|f| std::cmp::Reverse(number(f)));
    Ok(files)
}

fn move_timeline(from: &Path, to: &Path, name: &str) -> Result<()> {
    let (Some(source), Some(target)) = (timeline::file_of(from, name), timeline::file_of(to, name)) else {
        return Ok(());
    };
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(to.join("timelines"))?;
    fs::copy(&source, &target).with_context(|| format!("copying {}", source.display()))?;
    fs::remove_file(source)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::store::tests::{files, make};
    use super::super::tests::Fixture;
    use super::*;
    use crate::config::BufferPrefs;
    use crate::markers::timeline::Entry;

    const PREFS: BufferPrefs = BufferPrefs { hours: 6.0, gb: 64.0 };

    #[test]
    fn moving_takes_the_recordings_and_their_timelines_along() {
        let f = Fixture::new();
        let name = make(&f.root(), 7, 0, 6000, 10);
        timeline::add(&f.root(), &name, 0, &Entry::hotkey(100), 6000).unwrap();
        let buffer = f.open(PREFS);
        let target = f.dir.path().join("big/nightcap");
        buffer.change_root(&f.hub, &target, false).unwrap();
        assert_eq!(buffer.root(), target);
        assert_eq!(std::fs::read_to_string(&f.paths.pointer).unwrap(), format!("{}\n", target.display()));
        buffer.move_on(&f.hub);
        assert_eq!(files(&target.join("video")), std::slice::from_ref(&name));
        assert_eq!(files(&target.join("timelines")).len(), 1);
        assert!(!f.root().join("video").exists() && !f.root().join("timelines").exists());
        assert_eq!(buffer.roots(), std::slice::from_ref(&target));
        let saved = std::fs::read_to_string(&f.paths.settings).unwrap();
        assert!(saved.contains(&target.display().to_string()) && !saved.contains("root_move_from"), "{saved}");
    }

    #[test]
    fn the_running_recording_moves_once_it_has_ended() {
        let f = Fixture::new();
        let buffer = f.open(PREFS);
        buffer.recording_started(7, "A Game");
        let name = crate::recording::info::folder_name(7, time::OffsetDateTime::now_utc());
        let made = make(&f.root(), 7, 0, 6000, 10);
        std::fs::rename(f.root().join("video").join(made), f.root().join("video").join(&name)).unwrap();
        let target = f.dir.path().join("big");
        buffer.change_root(&f.hub, &target, true).unwrap();
        buffer.move_on(&f.hub);
        assert_eq!(files(&f.root().join("video")), std::slice::from_ref(&name), "it finishes where it is");
        assert_eq!(buffer.roots(), [target.clone(), f.root()]);
        buffer.recording_ended();
        buffer.move_on(&f.hub);
        assert_eq!(files(&target.join("video")), std::slice::from_ref(&name));
        assert_eq!(buffer.roots(), std::slice::from_ref(&target));
    }

    #[test]
    fn discarding_deletes_the_finished_footage() {
        let f = Fixture::new();
        make(&f.root(), 7, 0, 6000, 10);
        let buffer = f.open(PREFS);
        let target = f.dir.path().join("big");
        buffer.change_root(&f.hub, &target, true).unwrap();
        buffer.move_on(&f.hub);
        assert!(files(&target.join("video")).is_empty());
        assert!(!f.root().join("video").exists());
    }

    #[test]
    fn a_folder_that_cant_be_the_root_is_refused() {
        let f = Fixture::new();
        let buffer = f.open(PREFS);
        for target in [f.root().join("sub"), f.dir.path().to_path_buf(), f.dir.path().join("steam/x")] {
            assert!(buffer.change_root(&f.hub, &target, false).is_err(), "{}", target.display());
        }
        assert_eq!(buffer.root(), f.root());
    }

    #[test]
    fn a_move_left_unfinished_goes_on_after_a_restart() {
        let mut f = Fixture::new();
        let old = f.dir.path().join("old");
        let name = make(&old, 7, 0, 6000, 10);
        f.paths.move_from = Some(old.clone());
        let buffer = f.open(PREFS);
        assert_eq!(buffer.info().recordings.len(), 1, "what waits to be moved counts");
        buffer.move_on(&f.hub);
        assert_eq!(files(&f.root().join("video")), [name]);
    }
}
