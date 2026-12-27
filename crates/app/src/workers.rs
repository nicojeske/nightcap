//! What the main process does about a worker that stops working (ADR 0003): each worker says on its
//! standard output what it is doing, the watchdog kills one that writes no chunk, and a Game run is given up
//! after too many failures. Platform-neutral.

use std::collections::HashMap;
use std::hash::Hash;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// A worker that writes no chunk for this long is killed.
pub const STALL: Duration = Duration::from_secs(10);
/// How long a new worker may take to say what it does (the driver and the audio start first).
const STARTUP: Duration = Duration::from_secs(30);
/// Failures in one game run after which the run is given up.
pub const FAILURES: u32 = 3;

/// What a worker is doing.
#[derive(Debug, PartialEq)]
pub enum Report {
    /// Waiting for the Game's picture: nothing is due.
    Waiting,
    /// Starting or ending a Recording: it has [`STALL`] to get on.
    Busy,
    /// Writing the Recording in this folder: a chunk is due within [`STALL`] of the last one.
    Recording(PathBuf),
}

const PREFIX: &str = "nightcap-worker ";

impl Report {
    fn line(&self) -> String {
        match self {
            Report::Waiting => format!("{PREFIX}waiting"),
            Report::Busy => format!("{PREFIX}busy"),
            Report::Recording(folder) => format!("{PREFIX}recording {}", folder.to_string_lossy()),
        }
    }

    fn parse(line: &str) -> Option<Report> {
        let line = line.strip_prefix(PREFIX)?;
        match line {
            "waiting" => Some(Report::Waiting),
            "busy" => Some(Report::Busy),
            _ => line.strip_prefix("recording ").map(|folder| Report::Recording(folder.into())),
        }
    }

    /// The worker tells the main process.
    pub fn send(&self) {
        let mut out = std::io::stdout().lock();
        // a main process that is gone takes its workers with it
        let _ = writeln!(out, "{}", self.line()).and_then(|()| out.flush());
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

    pub fn observe(&mut self, report: Report, now: Instant) {
        self.deadline = Some(now + STALL);
        self.due = None;
        match report {
            Report::Waiting => self.deadline = None,
            Report::Busy => {}
            Report::Recording(folder) => self.due = Some((folder, 1)),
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

/// A worker under watch: its reports and its watchdog.
pub struct Watch {
    reports: Receiver<Report>,
    watchdog: Watchdog,
}

impl Watch {
    /// Reads the reports from the worker's standard output; anything else on it goes to standard error.
    pub fn new(output: impl Read + Send + 'static) -> Watch {
        let (send, reports) = mpsc::channel();
        let read = move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                match Report::parse(&line) {
                    Some(report) => drop(send.send(report)),
                    None => eprintln!("{line}"),
                }
            }
        };
        // without the thread the watchdog only sees the start
        if let Err(e) = thread::Builder::new().name("worker-reports".into()).spawn(read) {
            log::error!("can't read the worker's reports: {e}");
        }
        Watch { reports, watchdog: Watchdog::new(Instant::now()) }
    }

    pub fn stalled(&mut self) -> bool {
        let now = Instant::now();
        for report in self.reports.try_iter() {
            self.watchdog.observe(report, now);
        }
        self.watchdog.stalled(now)
    }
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
    fn a_report_is_one_line() {
        for report in [Report::Waiting, Report::Busy, Report::Recording("/r/video/bg_1 x".into())] {
            assert_eq!(Report::parse(&report.line()), Some(report));
        }
        assert_eq!(Report::parse("some driver's chatter"), None);
    }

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
        dog.observe(Report::Waiting, t);
        assert!(!dog.stalled(t + 3600 * S));
        dog.observe(Report::Busy, t + 3600 * S);
        assert!(dog.stalled(t + 3600 * S + STALL));
    }

    #[test]
    fn a_recording_is_stalled_when_no_chunk_arrives_for_ten_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut dog = Watchdog::new(t);
        dog.observe(Report::Recording(dir.path().into()), t);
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
    fn a_run_is_given_up_after_three_failures_and_each_run_counts_its_own() {
        let mut failures = Failures::default();
        assert!(!failures.failed(1));
        assert!(!failures.failed(1));
        assert!(!failures.failed(2));
        assert!(failures.failed(1));
        assert!(!failures.failed(2));
    }

    #[test]
    fn the_reports_come_through_the_workers_output() {
        let mut watch = Watch::new(std::io::Cursor::new("noise\nnightcap-worker waiting\n"));
        let deadline = Instant::now() + 5 * S;
        loop {
            assert!(!watch.stalled());
            if watch.watchdog.deadline.is_none() {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }
}
