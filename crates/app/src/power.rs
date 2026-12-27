//! Sleep, shutdown and logout, as the platform tells them: the recorder ends its Recording first, and only
//! then does the platform go on. Platform-neutral; `linux::power` and `windows::session` listen.

use std::sync::mpsc::{self, Sender, SyncSender};
use std::time::Duration;

/// What the platform announces. Dropping the sender in `Sleep` or `Shutdown` says the recorder is done.
#[derive(Debug)]
pub enum Power {
    /// The PC goes to sleep.
    Sleep(SyncSender<()>),
    Wake,
    /// The user logs out or the PC shuts down.
    Shutdown(SyncSender<()>),
}

/// How long a Recording may take to end before the PC sleeps: the platforms give a few seconds.
pub const SLEEP_LIMIT: Duration = Duration::from_secs(4);

/// Announces `event` to the recorder and waits up to `limit` for it to be done.
pub fn announce(events: &Sender<Power>, event: fn(SyncSender<()>) -> Power, limit: Duration) {
    let (done, wait) = mpsc::sync_channel(0);
    if events.send(event(done)).is_ok() && wait.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
        log::warn!("the recorder didn't finish in time");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn the_announcement_waits_until_the_recorder_is_done() {
        let (events, recorder) = mpsc::channel();
        let recording = thread::spawn(move || {
            let Ok(Power::Sleep(done)) = recorder.recv() else { panic!("no sleep") };
            thread::sleep(Duration::from_millis(50));
            drop(done);
        });
        let began = Instant::now();
        announce(&events, Power::Sleep, Duration::from_secs(10));
        assert!(began.elapsed() >= Duration::from_millis(50) && began.elapsed() < Duration::from_secs(10));
        recording.join().unwrap();
    }
}
