//! Taking Nightcap off this PC: what it put into the desktop (autostart, on Linux the Vulkan layer and the
//! portal's desktop file) and, if asked, the footage and the settings. The program itself is the installer's
//! (Windows) or the user's (the AppImage). Footage is deleted Recording by Recording, never a whole folder:
//! the root may hold other things, and on Windows the default root is the install folder.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::autostart::{self, remove_file};
use crate::buffer::store::{self, Recording};
use crate::config::Paths;

/// Nightcap's footage: in the root, in the root the pointer file names, and in the one being moved away from.
pub struct Footage {
    roots: Vec<PathBuf>,
    /// Roots that should hold footage and aren't there: their disk is unplugged, say.
    unreachable: Vec<PathBuf>,
    recordings: Vec<Recording>,
}

impl Footage {
    pub fn of(paths: &Paths) -> Footage {
        let pointed = std::fs::read_to_string(&paths.pointer).ok();
        let pointed = pointed.map(|p| PathBuf::from(p.trim_end_matches(['\n', '\r']))).filter(|p| p.is_absolute());
        let mut roots = vec![paths.root.clone()];
        for root in [pointed, paths.move_from.clone()].into_iter().flatten() {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let recordings = roots.iter().flat_map(|r| store::names(r).into_iter().filter_map(|n| store::read(r, &n)));
        let recordings = recordings.collect();
        // the default root that was never made holds nothing
        let unreachable = roots.iter().filter(|&r| !r.is_dir() && *r != paths.default_root).cloned().collect();
        Footage { roots, unreachable, recordings }
    }

    pub fn bytes(&self) -> u64 {
        self.recordings.iter().flat_map(|r| r.chunks.values()).map(|c| c.1).sum()
    }

    /// The footage that can't be seen, let alone deleted.
    pub fn unreachable(&self) -> &[PathBuf] {
        &self.unreachable
    }

    /// The size as the question says it.
    pub fn size(&self) -> String {
        let size = human_size(self.bytes());
        match self.unreachable.first() {
            Some(root) => format!("{size}, not counting {}, which can't be reached", root.display()),
            None => size,
        }
    }

    /// Deletes the Recordings with their Markers, then the folders that are empty afterwards.
    pub fn delete(&self) -> Result<()> {
        for recording in &self.recordings {
            store::delete(recording)?;
        }
        for root in &self.roots {
            remove_empty(&root.join("video"));
            remove_empty(&root.join("timelines"));
            remove_empty(root);
        }
        Ok(())
    }
}

/// Removes the folder if nothing is left in it.
fn remove_empty(folder: &Path) {
    let _ = std::fs::remove_dir(folder);
}

/// The settings, the pointer file and the log, and the folders that are empty afterwards.
pub fn delete_settings(paths: &Paths, log: &Path) -> Result<()> {
    for file in [&paths.settings, &paths.pointer] {
        remove_file(file)?;
    }
    // Windows keeps a log that someone still has open: not a reason to stop here
    for file in [log.to_path_buf(), log.with_extension("log.old")] {
        if let Err(e) = remove_file(&file) {
            log::warn!("{e:#}");
        }
    }
    for folder in [paths.settings.parent(), log.parent(), Some(paths.default_root.as_path())].into_iter().flatten() {
        remove_empty(folder);
    }
    Ok(())
}

/// Removes what makes the desktop start Nightcap or load its layer. The footage and the settings stay.
pub fn remove_integration(paths: &Paths) -> Result<()> {
    autostart::apply(&paths.config_home, false)?;
    if cfg!(target_os = "linux") {
        remove_layer(&paths.data_home)?;
        remove_file(&paths.data_home.join("applications/de.nicojeske.nightcap.desktop"))?;
        remove_file(&paths.data_home.join("icons/de.nicojeske.nightcap.png"))?;
    }
    Ok(())
}

/// The manifests first: one must never name a library that is gone.
fn remove_layer(data_home: &Path) -> Result<()> {
    for bits in ["64", "32"] {
        remove_file(&data_home.join(format!("vulkan/implicit_layer.d/nightcap_{bits}.json")))?;
    }
    for bits in ["64", "32"] {
        let folder = data_home.join("nightcap/layer").join(bits);
        remove_file(&folder.join("libnightcap_layer.so"))?;
        remove_empty(&folder);
    }
    remove_empty(&data_home.join("nightcap/layer"));
    remove_empty(&data_home.join("nightcap"));
    Ok(())
}

/// "12.3 GB", and below 1 GB "512 MB", as the window says it (`gigabytes` in ui/src/model.ts).
pub fn human_size(bytes: u64) -> String {
    if bytes < 999_500_000 { format!("{:.0} MB", bytes as f64 / 1e6) } else { format!("{:.1} GB", bytes as f64 / 1e9) }
}

/// Removes Nightcap from this PC: always what it put into the desktop, the footage and settings if asked.
/// Returns the roots whose footage was asked to go and couldn't be reached: with any, the settings and the
/// pointer file stay, as they say where it is.
pub fn run(paths: &Paths, log: &Path, delete_footage: bool) -> Result<Vec<PathBuf>> {
    remove_integration(paths)?;
    if !delete_footage {
        return Ok(vec![]);
    }
    let footage = Footage::of(paths);
    footage.delete()?;
    if footage.unreachable.is_empty() {
        delete_settings(paths, log)?;
    }
    Ok(footage.unreachable)
}

// the layer and the autostart entry under test are Linux's
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::buffer::store::tests::make;
    use std::fs;

    struct Installed {
        dir: tempfile::TempDir,
        paths: Paths,
        log: PathBuf,
    }

    fn write(file: &Path, text: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn installed() -> Installed {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path();
        let env = |k: &str| match k {
            "HOME" => Some(t.display().to_string()),
            _ => None,
        };
        let paths = Paths::new(env, "{}").unwrap();
        for file in [
            "vulkan/implicit_layer.d/nightcap_64.json",
            "vulkan/implicit_layer.d/nightcap_32.json",
            "vulkan/implicit_layer.d/other.json",
            "nightcap/layer/64/libnightcap_layer.so",
            "nightcap/layer/32/libnightcap_layer.so",
            "applications/de.nicojeske.nightcap.desktop",
            "icons/de.nicojeske.nightcap.png",
        ] {
            write(&paths.data_home.join(file), "x");
        }
        write(&autostart::entry(&paths.config_home), "x");
        write(&paths.settings, "{}");
        write(&paths.pointer, &format!("{}\n", paths.root.display()));
        let log = t.join(".local/state/nightcap/nightcap.log");
        write(&log, "x");
        make(&paths.root, 7, 1, 6000, 100);
        Installed { dir, paths, log }
    }

    #[test]
    fn keeping_the_footage_removes_the_layer_and_the_desktop_files_only() {
        let i = installed();
        run(&i.paths, &i.log, false).unwrap();
        let data = &i.paths.data_home;
        assert!(!data.join("vulkan/implicit_layer.d/nightcap_64.json").exists());
        assert!(!data.join("vulkan/implicit_layer.d/nightcap_32.json").exists());
        assert!(data.join("vulkan/implicit_layer.d/other.json").exists());
        assert!(!data.join("nightcap/layer").exists());
        assert!(!data.join("applications/de.nicojeske.nightcap.desktop").exists());
        assert!(!data.join("icons/de.nicojeske.nightcap.png").exists());
        assert!(!autostart::entry(&i.paths.config_home).exists());
        assert!(i.paths.pointer.exists() && i.paths.settings.exists() && i.log.exists());
        assert!(Footage::of(&i.paths).bytes() > 0);
    }

    #[test]
    fn the_footage_option_takes_the_recordings_and_settings_and_nothing_else_in_the_root() {
        let mut i = installed();
        let big = i.dir.path().join("big");
        write(&big.join("holiday.jpg"), "x");
        write(&big.join("video/mine.mp4"), "x");
        make(&big, 8, 2, 3000, 100);
        i.paths.root = big.clone();
        // the pointer still names the old root
        let footage = Footage::of(&i.paths);
        assert_eq!(footage.recordings.len(), 2);
        run(&i.paths, &i.log, true).unwrap();
        assert!(big.join("holiday.jpg").exists() && big.join("video/mine.mp4").exists());
        assert_eq!(fs::read_dir(big.join("video")).unwrap().count(), 1);
        assert!(!i.paths.default_root.exists(), "Nightcap's own folder is empty and goes");
        assert!(!i.paths.pointer.exists() && !i.paths.settings.exists() && !i.log.exists());
    }

    #[test]
    fn footage_on_a_drive_that_isnt_there_is_not_claimed_to_be_removed() {
        let mut i = installed();
        let gone = i.dir.path().join("unplugged/Nightcap");
        i.paths.root = gone.clone();
        write(&i.paths.pointer, &format!("{}\n", gone.display()));
        let left = run(&i.paths, &i.log, true).unwrap();
        assert_eq!(left, [gone]);
        // the settings and the pointer file say where it is, so they stay
        assert!(i.paths.pointer.exists() && i.paths.settings.exists());
    }

    #[test]
    fn a_default_root_that_was_never_made_holds_no_footage() {
        let i = installed();
        fs::remove_dir_all(&i.paths.default_root).unwrap();
        assert_eq!(run(&i.paths, &i.log, true).unwrap(), Vec::<PathBuf>::new());
        assert!(!i.paths.pointer.exists());
    }

    #[test]
    fn the_size_is_that_of_the_chunks() {
        let i = installed();
        // two 3 s chunks in six streams, 100 bytes each
        assert_eq!(Footage::of(&i.paths).bytes(), 1200);
        assert_eq!(Footage::of(&i.paths).size(), "0 MB");
    }
}
