//! `nightcap` with no subcommand: runs the main process and starts it again when it crashes. It does
//! nothing else, so that it doesn't crash with it.

use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

/// Crashes after which the main process is started again, within [`WINDOW`].
const RESTARTS: usize = 3;
const WINDOW: Duration = Duration::from_secs(10 * 60);

/// The restarts of the last ten minutes.
#[derive(Default)]
pub struct Restarts(Vec<Instant>);

impl Restarts {
    /// Whether a crash at `now` is followed by another start.
    pub fn allow(&mut self, now: Instant) -> bool {
        self.0.retain(|&at| now.duration_since(at) < WINDOW);
        if self.0.len() >= RESTARTS {
            return false;
        }
        self.0.push(now);
        true
    }
}

/// Runs the main process until it quits, or crashes too often.
pub fn run() -> Result<()> {
    platform::prepare();
    let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
    let mut restarts = Restarts::default();
    let mut restarted = false;
    loop {
        let mut command = Command::new(&exe);
        command.arg("main");
        if restarted {
            command.arg("--restarted");
        }
        platform::tie(&mut command);
        let mut child = command.spawn().context("starting Nightcap")?;
        let status = platform::wait(&mut child)?;
        let Some(status) = status.filter(|s| !s.success() && !platform::ended_with_the_session(*s)) else {
            return Ok(());
        };
        log::error!("Nightcap crashed ({status})");
        // a logout takes a moment to reach this process too
        thread::sleep(Duration::from_secs(1));
        if platform::stopping() || platform::session_gone() {
            return Ok(());
        }
        if !restarts.allow(Instant::now()) {
            notify();
            bail!("Nightcap stopped after crashing");
        }
        restarted = true;
    }
}

fn notify() {
    log::error!("Nightcap stopped after crashing");
    let mut notification = notify_rust::Notification::new();
    notification.appname("Nightcap").summary("Nightcap stopped after crashing").body(
        "It crashed 4 times within 10 minutes, so it isn't started again and nothing is recorded. The log says what \
         went wrong.",
    );
    // the name Windows knows the installed app by, as the shell's notifications use it
    #[cfg(windows)]
    if !std::env::current_exe().is_ok_and(|exe| exe.components().any(|c| c.as_os_str() == "target")) {
        notification.app_id("de.nicojeske.nightcap");
    }
    if let Err(e) = notification.show() {
        log::warn!("no notification: {e}");
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Child;
    use std::sync::atomic::{AtomicBool, Ordering};

    static STOP: AtomicBool = AtomicBool::new(false);
    /// The signals that ask to stop: logout, shutdown, a terminal closed.
    const STOPS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

    extern "C" fn stop(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }

    pub fn prepare() {
        for signal in STOPS {
            // SAFETY: the handler only stores a flag
            unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
        }
    }

    pub fn stopping() -> bool {
        STOP.load(Ordering::Relaxed)
    }

    /// A main process whose supervisor dies ends cleanly: nothing would restart it.
    pub fn tie(command: &mut Command) {
        let parent = std::process::id();
        // SAFETY: only async-signal-safe calls between fork and exec
        unsafe {
            command.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                if libc::getppid() as u32 != parent {
                    libc::_exit(0);
                }
                Ok(())
            });
        }
    }

    /// Waits for the main process; a signal to stop is passed on to it.
    pub fn wait(child: &mut Child) -> Result<Option<ExitStatus>> {
        let mut told = false;
        loop {
            if let Some(status) = child.try_wait().context("waiting for Nightcap")? {
                return Ok((!stopping()).then_some(status));
            }
            if stopping() && !told {
                // SAFETY: our child, not yet reaped, so the pid is still its own
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
                told = true;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn ended_with_the_session(status: ExitStatus) -> bool {
        status.signal().is_some_and(|s| STOPS.contains(&s))
    }

    /// The compositor is gone: GTK ends a process whose display closes, and a logout does that.
    pub fn session_gone() -> bool {
        let (Some(runtime), Some(display)) = (std::env::var_os("XDG_RUNTIME_DIR"), std::env::var_os("WAYLAND_DISPLAY"))
        else {
            return false;
        };
        UnixStream::connect(std::path::Path::new(&runtime).join(display)).is_err()
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::process::Child;
    use windows::Win32::System::Threading::SetProcessShutdownParameters;
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};

    /// `DBG_TERMINATE_PROCESS` and `STATUS_CONTROL_C_EXIT`: how Windows ends a process it closes.
    const ENDED: [u32; 2] = [0x4001_0004, 0xC000_013A];

    /// Shut down after the main process, to see that it ended.
    pub fn prepare() {
        // SAFETY: plain values
        let _ = unsafe { SetProcessShutdownParameters(0x100, 0) };
    }

    pub fn stopping() -> bool {
        false
    }

    pub fn tie(_: &mut Command) {}

    pub fn wait(child: &mut Child) -> Result<Option<ExitStatus>> {
        child.wait().context("waiting for Nightcap").map(Some)
    }

    pub fn ended_with_the_session(status: ExitStatus) -> bool {
        session_gone() || status.code().is_some_and(|c| ENDED.contains(&(c as u32)))
    }

    pub fn session_gone() -> bool {
        // SAFETY: reads a system value
        unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn three_restarts_in_ten_minutes_and_no_fourth() {
        let t = Instant::now();
        let mut restarts = Restarts::default();
        assert!(restarts.allow(t));
        assert!(restarts.allow(t + MINUTE));
        assert!(restarts.allow(t + 2 * MINUTE));
        assert!(!restarts.allow(t + 9 * MINUTE));
    }

    #[test]
    fn a_crash_more_than_ten_minutes_ago_no_longer_counts() {
        let t = Instant::now();
        let mut restarts = Restarts::default();
        for n in 0..3 {
            assert!(restarts.allow(t + n * MINUTE));
        }
        assert!(restarts.allow(t + 10 * MINUTE));
        assert!(!restarts.allow(t + 10 * MINUTE + Duration::from_secs(30)));
    }
}
