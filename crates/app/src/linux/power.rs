//! Sleep and shutdown from logind: Nightcap holds a delay inhibitor, so the PC only goes on once the
//! Recording is finished.

use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedFd;

use crate::power::{Power, SLEEP_LIMIT, announce};

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Manager {
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    fn prepare_for_shutdown(&self, start: bool) -> zbus::Result<()>;
}

/// Announces to `events` what logind says. Without logind Nightcap records all the same: a Recording then
/// ends with whatever the sleep or shutdown leaves, which the next start repairs.
pub fn watch(events: Sender<Power>) {
    let listen = move || {
        if let Err(e) = listen(&events) {
            log::warn!("no word from logind about sleep and shutdown: {e:#}");
        }
    };
    if let Err(e) = thread::Builder::new().name("logind".into()).spawn(listen) {
        log::error!("can't listen to logind: {e}");
    }
}

fn listen(events: &Sender<Power>) -> Result<()> {
    let bus = Connection::system().context("no system bus")?;
    let manager = ManagerProxyBlocking::new(&bus).context("no logind")?;
    let signals = manager.inner().receive_all_signals().context("can't listen for logind's signals")?;
    let inhibit = || {
        manager
            .inhibit("sleep:shutdown", "Nightcap", "Finishing the Recording", "delay")
            .inspect_err(|e| log::warn!("can't delay sleep and shutdown: {e}"))
            .ok()
    };
    // held until the Recording is finished: closing it lets the PC go on
    let mut inhibitor = inhibit();
    for signal in signals {
        let header = signal.header();
        let Some(member) = header.member() else { continue };
        let Ok(start) = signal.body().deserialize::<bool>() else { continue };
        match (member.as_str(), start) {
            ("PrepareForSleep", true) => announce(events, Power::Sleep, SLEEP_LIMIT + Duration::from_secs(1)),
            ("PrepareForShutdown", true) => announce(events, Power::Shutdown, Duration::from_secs(30)),
            ("PrepareForSleep", false) => {
                let _ = events.send(Power::Wake);
                inhibitor = inhibit();
                continue;
            }
            _ => continue,
        }
        drop(inhibitor.take());
    }
    Ok(())
}
