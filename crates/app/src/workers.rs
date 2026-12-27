//! What the main process does about a worker that stops working (ADR 0003): going by what the worker
//! reports, the watchdog gives up on one that writes no chunk, and a Game run is given up after too many
//! failures. Platform-neutral.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::encode::{DISK_FULL_EXIT, NO_NVENC_EXIT};
use crate::report::Report;

/// A worker that writes no chunk for this long is killed.
pub const STALL: Duration = Duration::from_secs(10);
/// How long a new worker may take to say what it does (the driver and the audio start first).
const STARTUP: Duration = Duration::from_secs(30);
/// Failures in one game run after which the run is given up.
pub const FAILURES: u32 = 3;

/// What a worker's end means.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Exit {
    /// It wrote its Recording.
    Finished,
    /// It ended well, but never got a picture to record: that says nothing about recording working.
    Nothing,
    /// NVENC won't open: the run isn't recorded.
    NoNvenc,
    /// The disk has no room: the run isn't recorded, and it is no failure of the worker's.
    DiskFull,
    /// It didn't finish while the main process was ending it anyway.
    Stopped,
    /// A failure, counted against the game run.
    Failed,
}

/// `code` is None for a worker that was killed or is lost; `stopping` says the main process asked it to end,
/// `recorded` that it started a Recording.
pub fn exit_of(code: Option<i32>, stopping: bool, recorded: bool, disk_is_full: impl FnOnce() -> bool) -> Exit {
    match code {
        Some(0) if recorded => Exit::Finished,
        Some(0) => Exit::Nothing,
        Some(code) if code == i32::from(NO_NVENC_EXIT) => Exit::NoNvenc,
        Some(code) if code == i32::from(DISK_FULL_EXIT) => Exit::DiskFull,
        _ if stopping => Exit::Stopped,
        _ if disk_is_full() => Exit::DiskFull,
        _ => Exit::Failed,
    }
}

/// Watches one worker for chunks.
pub struct Watchdog {
    deadline: Option<Instant>,
    /// The folder being written and the number of the video chunk that is due.
    due: Option<(PathBuf, u32)>,
}

impl Watchdog {
    pub fn new(now: Instant) -> Watchdog {
        Watchdog { deadline: Some(now + STARTUP), due: None }
    }

    pub fn observe(&mut self, report: &Report, now: Instant) {
        // a window that comes and goes changes nothing: the Recording's chunks go on
        if matches!(report, Report::Lost | Report::Found) {
            return;
        }
        self.deadline = Some(now + STALL);
        self.due = None;
        match report {
            // a black window is waited for like none
            Report::Waiting | Report::Black => self.deadline = None,
            Report::Recording { folder, .. } => self.due = Some((folder.clone(), 1)),
            Report::Busy | Report::Lost | Report::Found => {}
        }
    }

    /// Whether the worker hasn't done what was due in time.
    pub fn stalled(&mut self, now: Instant) -> bool {
        if let Some((folder, next)) = &mut self.due {
            while chunk(folder, *next).exists() {
                *next += 1;
                self.deadline = Some(now + STALL);
            }
        }
        self.deadline.is_some_and(|deadline| now >= deadline)
    }
}

fn chunk(folder: &Path, number: u32) -> PathBuf {
    folder.join(format!("chunk-stream0-{number:05}.m4s"))
}

/// How often the workers of each game run have failed.
pub struct Failures<Run>(HashMap<Run, u32>);

impl<Run> Default for Failures<Run> {
    fn default() -> Self {
        Failures(HashMap::new())
    }
}

impl<Run: Eq + Hash> Failures<Run> {
    /// Counts a failure in `run`; true when the run is to be given up.
    pub fn failed(&mut self, run: Run) -> bool {
        let count = self.0.entry(run).or_insert(0);
        *count += 1;
        *count >= FAILURES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn a_worker_that_says_nothing_is_stalled_after_its_startup() {
        let t = Instant::now();
        let mut dog = Watchdog::new(t);
        assert!(!dog.stalled(t + STARTUP - S));
        assert!(dog.stalled(t + STARTUP));
    }

    #[test]
    fn waiting_for_the_game_is_no_stall() {
        let t = Instant::now();
        let mut dog = Watchdog::new(t);
        dog.observe(&Report::Waiting, t);
        assert!(!dog.stalled(t + 3600 * S));
        dog.observe(&Report::Busy, t + 3600 * S);
        assert!(dog.stalled(t + 3600 * S + STALL));
    }

    #[test]
    fn a_recording_is_stalled_when_no_chunk_arrives_for_ten_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut dog = Watchdog::new(t);
        dog.observe(&Report::Recording { width: 1920, height: 1080, folder: dir.path().into() }, t);
        assert!(!dog.stalled(t + 9 * S));
        std::fs::write(chunk(dir.path(), 1), "").unwrap();
        assert!(!dog.stalled(t + 9 * S));
        assert!(!dog.stalled(t + 18 * S));
        std::fs::write(chunk(dir.path(), 2), "").unwrap();
        assert!(!dog.stalled(t + 18 * S));
        assert!(!dog.stalled(t + 27 * S));
        assert!(dog.stalled(t + 28 * S));
    }

    #[test]
    fn a_full_disk_is_no_failure_of_the_worker() {
        let full = i32::from(DISK_FULL_EXIT);
        assert_eq!(exit_of(Some(full), false, true, || false), Exit::DiskFull);
        assert_eq!(exit_of(Some(full), true, true, || false), Exit::DiskFull);
        // a worker that died some other way, say killed by the watchdog, on a disk without room
        assert_eq!(exit_of(None, false, true, || true), Exit::DiskFull);
        assert_eq!(exit_of(Some(1), false, true, || true), Exit::DiskFull);
        assert_eq!(exit_of(Some(1), false, true, || false), Exit::Failed);
        assert_eq!(exit_of(None, false, true, || false), Exit::Failed);
        assert_eq!(exit_of(None, true, true, || true), Exit::Stopped);
        assert_eq!(exit_of(Some(0), false, true, || true), Exit::Finished);
        assert_eq!(exit_of(Some(i32::from(NO_NVENC_EXIT)), false, true, || false), Exit::NoNvenc);
    }

    #[test]
    fn a_worker_that_ends_without_having_recorded_says_nothing_about_recording_working() {
        assert_eq!(exit_of(Some(0), false, false, || false), Exit::Nothing);
        assert_eq!(exit_of(Some(0), false, true, || false), Exit::Finished);
    }

    #[test]
    fn a_run_is_given_up_after_three_failures_and_each_run_counts_its_own() {
        let mut failures = Failures::default();
        assert!(!failures.failed(1));
        assert!(!failures.failed(1));
        assert!(!failures.failed(2));
        assert!(failures.failed(1));
        assert!(!failures.failed(2));
    }
}
