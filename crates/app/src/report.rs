//! What a worker tells the main process, a line at a time on its standard output (its log goes to standard
//! error). Platform-neutral.

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;

#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    /// Waiting for the Game's picture: nothing is due from the worker.
    Waiting,
    /// Starting or ending a Recording.
    Busy,
    /// A Recording of this size has started, into this folder.
    Recording { width: u32, height: u32, folder: PathBuf },
    /// The window shows nothing but black yet (Windows).
    Black,
    /// The Game window is gone; the Recording waits for it.
    Lost,
    /// The window is back, and the Recording goes on.
    Found,
}

impl Report {
    fn line(&self) -> String {
        match self {
            Report::Waiting => "waiting".into(),
            Report::Busy => "busy".into(),
            Report::Recording { width, height, folder } => {
                format!("recording {width} {height} {}", folder.to_string_lossy())
            }
            Report::Black => "black".into(),
            Report::Lost => "lost".into(),
            Report::Found => "found".into(),
        }
    }

    fn parse(line: &str) -> Option<Report> {
        // the folder, last, may have spaces
        let mut words = line.splitn(4, ' ');
        Some(match words.next()? {
            "waiting" => Report::Waiting,
            "busy" => Report::Busy,
            "recording" => Report::Recording {
                width: words.next()?.parse().ok()?,
                height: words.next()?.parse().ok()?,
                folder: words.next()?.into(),
            },
            "black" => Report::Black,
            "lost" => Report::Lost,
            "found" => Report::Found,
            _ => return None,
        })
    }

    /// Tells the main process (called in a worker). One that is gone doesn't listen.
    pub fn send(&self) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", self.line()).and_then(|()| out.flush());
    }
}

/// Reads a worker's reports from its standard output, on a thread of their own.
pub fn listen(output: impl Read + Send + 'static) -> std::io::Result<mpsc::Receiver<Report>> {
    let (tell, reports) = mpsc::channel();
    thread::Builder::new().name("reports".into()).spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { return };
            if let Some(report) = Report::parse(&line)
                && tell.send(report).is_err()
            {
                return;
            }
        }
    })?;
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_worker_says_is_read_back() {
        let recording = Report::Recording { width: 2560, height: 1440, folder: "/r/video/bg_1 x".into() };
        let all = [Report::Waiting, Report::Busy, recording, Report::Black, Report::Lost, Report::Found];
        let text: String = all.iter().map(|r| r.line() + "\n").collect();
        let heard: Vec<Report> = listen(std::io::Cursor::new(format!("noise\n{text}"))).unwrap().iter().collect();
        assert_eq!(heard, all);
    }
}
