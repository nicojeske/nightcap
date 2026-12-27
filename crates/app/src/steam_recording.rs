//! The warning that Steam recording is still on: read from every account's `localconfig.vdf`, at start and
//! whenever one changes. Nightcap records on meanwhile, and never writes Steam's settings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::hub::{Hub, Section, Warning};
use crate::steam::localconfig;

pub const WARNING: &str = "steam-recording";

/// How often the files are looked at.
const EVERY: Duration = Duration::from_secs(2);

/// Follows the accounts' files.
#[derive(Default)]
pub struct Monitor {
    /// Per file: when it changed last and its size, and what it said when it was last readable.
    seen: HashMap<PathBuf, (Stamp, bool)>,
}

type Stamp = (Option<SystemTime>, u64);

impl Monitor {
    /// Reads what changed in the Steam installation at `steam`, and raises or clears the warning.
    pub fn look(&mut self, steam: &Path, hub: &Hub) {
        let files = localconfig::files(steam);
        self.seen.retain(|file, _| files.contains(file));
        for file in files {
            let Ok(meta) = std::fs::metadata(&file) else {
                // gone, or being replaced right now: a file that stays gone is forgotten with its account
                continue;
            };
            let stamp = (meta.modified().ok(), meta.len());
            if self.seen.get(&file).is_some_and(|(seen, _)| *seen == stamp) {
                continue;
            }
            // Steam may be writing it: then it is read again next time
            let Some(config) = std::fs::read_to_string(&file).ok().and_then(|text| localconfig::parse(&text)) else {
                continue;
            };
            self.seen.insert(file, (stamp, config.records_in_background()));
        }
        if self.seen.values().any(|(_, on)| *on) {
            let body = "Steam records your games in the background too, so your PC pays for two recorders. \
                        Turn Steam's recording off in Steam under Settings → Game Recording. Nightcap keeps \
                        recording meanwhile, and never changes Steam's settings.";
            // only once: the hub tells the tray and the window of every raise
            if !hub.status().warnings.iter().any(|w| w.id == WARNING) {
                let warning = Warning::new(WARNING, Section::Status, "Steam recording is still on", body);
                hub.raise(warning.opens("Open Steam's settings", "steam://open/settings"));
            }
        } else {
            hub.clear(WARNING);
        }
    }
}

/// Looks once, so the warning is there before `status` is answered, then keeps looking on its own thread.
/// `steam` finds the installation, which may be installed later.
pub fn watch(hub: std::sync::Arc<Hub>, steam: impl Fn() -> Option<PathBuf> + Send + 'static) -> std::io::Result<()> {
    let mut monitor = Monitor::default();
    let mut look = move |hub: &Hub| {
        if let Some(steam) = steam() {
            monitor.look(&steam, hub);
        }
    };
    look(&hub);
    thread::Builder::new().name("steam-recording".into()).spawn(move || {
        loop {
            thread::sleep(EVERY);
            look(&hub);
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn account(steam: &Path, id: u32, text: &str) {
        let dir = steam.join(format!("userdata/{id}/config"));
        fs::create_dir_all(&dir).unwrap();
        // as Steam does it: written beside it, then renamed over it
        fs::write(dir.join("new"), text).unwrap();
        fs::rename(dir.join("new"), dir.join("localconfig.vdf")).unwrap();
    }

    fn mode(mode: &str, padding: usize) -> String {
        let pad = " ".repeat(padding);
        format!(
            "\"UserLocalConfigStore\"\n{{{pad}\n\"GameRecording\"\n{{\n\"BackgroundRecordMode\" \"{mode}\"\n}}\n}}\n"
        )
    }

    fn warned(hub: &Hub) -> bool {
        hub.status().warnings.iter().any(|w| w.id == WARNING)
    }

    #[test]
    fn the_warning_follows_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, mut monitor) = (Hub::default(), Monitor::default());
        monitor.look(dir.path(), &hub);
        assert!(!warned(&hub), "no account yet");
        account(dir.path(), 1, &mode("1", 0));
        monitor.look(dir.path(), &hub);
        assert!(warned(&hub));
        let action = hub.status().warnings[0].action.clone().expect("a way to turn it off");
        assert_eq!(action.url.as_deref(), Some("steam://open/settings"));
        account(dir.path(), 1, &mode("0", 1));
        monitor.look(dir.path(), &hub);
        assert!(!warned(&hub));
    }

    #[test]
    fn any_account_with_it_on_warns() {
        let dir = tempfile::tempdir().unwrap();
        account(dir.path(), 1, &mode("0", 0));
        account(dir.path(), 2, &mode("1", 0));
        let (hub, mut monitor) = (Hub::default(), Monitor::default());
        monitor.look(dir.path(), &hub);
        assert!(warned(&hub));
        fs::remove_dir_all(dir.path().join("userdata/2")).unwrap();
        monitor.look(dir.path(), &hub);
        assert!(!warned(&hub));
    }

    #[test]
    fn a_half_written_file_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        account(dir.path(), 1, &mode("1", 0));
        let (hub, mut monitor) = (Hub::default(), Monitor::default());
        monitor.look(dir.path(), &hub);
        account(dir.path(), 1, "\"UserLocalConfigStore\"\n{\n\"GameRec");
        monitor.look(dir.path(), &hub);
        assert!(warned(&hub));
    }
}
