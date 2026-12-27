//! Nightcap's log: stderr, and the log file "Open log" opens. The main process and its workers append to
//! the same file.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result};

/// A log this big is put aside at the next start (one old log is kept).
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// `$XDG_STATE_HOME/nightcap/nightcap.log`, or `%LOCALAPPDATA%\Nightcap\logs\nightcap.log`.
pub fn path(var: impl Fn(&str) -> Option<PathBuf>) -> Result<PathBuf> {
    let var = |name| var(name).filter(|v| !v.as_os_str().is_empty());
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA").context("LOCALAPPDATA isn't set")?.join("Nightcap/logs")
    } else {
        let state = var("XDG_STATE_HOME").or_else(|| Some(var("HOME")?.join(".local/state")));
        state.context("HOME isn't set")?.join("nightcap")
    };
    Ok(dir.join("nightcap.log"))
}

/// This process's log file.
pub fn this_users() -> Result<PathBuf> {
    path(|k| std::env::var_os(k).map(PathBuf::from))
}

/// Puts a big log aside. Only the main process does this, before anything writes to it.
pub fn rotate(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
}

/// Writes to stderr and, if it could be opened, to the file.
pub struct Logger {
    file: Mutex<Option<File>>,
}

impl Logger {
    pub fn open(path: Result<PathBuf>) -> Logger {
        let file = path.ok().and_then(|path| {
            std::fs::create_dir_all(path.parent()?).ok()?;
            OpenOptions::new().create(true).append(true).open(path).ok()
        });
        Logger { file: Mutex::new(file) }
    }
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // the window's libraries are chatty at info
        let ours = metadata.target().starts_with("nightcap");
        metadata.level() <= if ours { log::Level::Info } else { log::Level::Warn }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = time::OffsetDateTime::now_utc();
        let line = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}Z [{}] {} {}\n",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            now.millisecond(),
            std::process::id(),
            record.level(),
            record.args()
        );
        let _ = std::io::stderr().write_all(line.as_bytes());
        if let Some(file) = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
            // one write: lines of the main process and a worker don't mix
            let _ = file.write_all(line.as_bytes());
        }
    }

    fn flush(&self) {}
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use log::Log as _;

    #[test]
    fn the_log_lives_in_the_state_folder() {
        let p = path(|k| (k == "HOME").then(|| "/home/a".into())).unwrap();
        assert_eq!(p, PathBuf::from("/home/a/.local/state/nightcap/nightcap.log"));
        let p = path(|k| (k == "XDG_STATE_HOME").then(|| "/s".into())).unwrap();
        assert_eq!(p, PathBuf::from("/s/nightcap/nightcap.log"));
    }

    #[test]
    fn nightcaps_lines_go_to_the_file_and_a_big_log_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/nightcap.log");
        let logger = Logger::open(Ok(path.clone()));
        logger.log(
            &log::Record::builder().target("nightcap::x").level(log::Level::Info).args(format_args!("hi")).build(),
        );
        logger.log(&log::Record::builder().target("zbus").level(log::Level::Info).args(format_args!("noise")).build());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("INFO hi\n") && !text.contains("noise"), "{text}");
        std::fs::File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        rotate(&path);
        assert!(!path.exists() && path.with_extension("log.old").exists());
    }
}
