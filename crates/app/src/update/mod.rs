//! Updates: a check at each start and on "Check now", a notification once per new version, and an install
//! that waits until no Game runs. What a release is and how it is installed is a [`Source`]'s business
//! ([`plugin`]: Tauri's updater).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Result;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::hub::Hub;
use crate::settings;

pub mod plugin;

/// Names a folder that serves `latest.json` and `beta.json` in place of the public feeds. For tests: the
/// signature check and the no-downgrade rule hold whatever it serves.
pub const FEEDS_ENV: &str = "NIGHTCAP_UPDATE_FEEDS";

const RELEASES: &str = "https://github.com/nicojeske/nightcap/releases";

/// The feed to check: `latest.json` (releases), or with Beta updates `beta.json`. `base` replaces the
/// public feeds with a folder that serves both (tests).
pub fn feed(base: Option<&str>, beta: bool) -> String {
    let file = if beta { "beta.json" } else { "latest.json" };
    match base {
        Some(base) => format!("{}/{file}", base.trim_end_matches('/')),
        // `latest` skips prereleases; the `feeds` release holds the newer of beta and release
        None if beta => format!("{RELEASES}/download/feeds/{file}"),
        None => format!("{RELEASES}/latest/download/{file}"),
    }
}

/// Whether `release` is offered to an installed `current`: only a newer one, so switching Beta updates off
/// never downgrades, and no beta unless Beta updates are on.
pub fn offered(current: &Version, release: &Version, beta: bool) -> bool {
    release > current && (beta || release.pre.is_empty())
}

/// Where releases come from.
pub trait Source: Send + Sync {
    /// The release Nightcap would update to, if any.
    fn check(&self, beta: bool) -> Result<Option<Arc<dyn Package>>>;

    /// Starts the installed release once this Nightcap is gone. (On Windows installing never returns: the
    /// installer does this.)
    fn relaunch(&self) -> Result<()>;
}

/// A release that was found.
pub trait Package: Send + Sync {
    fn version(&self) -> String;
    /// The release's file, its signature verified.
    fn download(&self) -> Result<Vec<u8>>;
    fn install(&self, bytes: &[u8]) -> Result<()>;
}

/// What the tray, the window and `status` say about updates.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    /// This build updates itself: the installed Windows app, or the AppImage.
    pub supported: bool,
    /// The Beta updates switch.
    pub beta: bool,
    pub checking: bool,
    /// A check has finished since the start.
    pub checked: bool,
    /// The newer version that was found.
    pub available: Option<String>,
    /// Set once the user asked to install.
    pub install: Option<Install>,
    /// Why the last check or install failed.
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Install {
    /// Until no Game runs.
    Waiting {
        game: String,
    },
    Downloading,
    Installing,
}

#[derive(Default)]
struct Inner {
    status: UpdateStatus,
    check_due: bool,
    /// The release `status.available` names.
    package: Option<Arc<dyn Package>>,
    /// Its file, once downloaded.
    bytes: Option<Arc<Vec<u8>>>,
    wanted: bool,
    /// Installed; the new version is started once no Game runs.
    relaunch_due: bool,
}

/// Every method but [`step`](Self::step) and [`run`](Self::run) returns at once; the work is theirs.
pub struct Updates {
    hub: Arc<Hub>,
    source: Box<dyn Source>,
    settings: PathBuf,
    inner: Mutex<Inner>,
    wake: Condvar,
}

/// A Game that started or ended is noticed this soon.
const TICK: Duration = Duration::from_millis(500);

impl Updates {
    /// A start: one check is due.
    pub fn new(hub: Arc<Hub>, source: Box<dyn Source>, settings: PathBuf, supported: bool) -> Updates {
        let beta = settings::load_updates(&settings).map(|u| u.beta).unwrap_or_else(|e| {
            log::warn!("{e:#}");
            false
        });
        let status = UpdateStatus { supported, beta, ..UpdateStatus::default() };
        let inner = Inner { status, check_due: supported, ..Inner::default() };
        let updates = Updates { hub, source, settings, inner: Mutex::new(inner), wake: Condvar::new() };
        updates.publish(&updates.inner());
        updates
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, inner: &Inner) {
        self.hub.set_update(inner.status.clone());
    }

    /// "Check now".
    pub fn check(&self) {
        let mut inner = self.inner();
        if inner.status.supported {
            inner.check_due = true;
            inner.status.checking = true;
            self.publish(&inner);
            self.wake.notify_all();
        }
    }

    /// The click: installs what was found, once no Game runs.
    pub fn install(&self) {
        let mut inner = self.inner();
        if inner.package.is_some() && !inner.relaunch_due {
            inner.wanted = true;
            inner.status.error = None;
            inner.status.install = Some(match self.hub.busy() {
                Some(game) => Install::Waiting { game },
                None => Install::Downloading,
            });
            self.publish(&inner);
            self.wake.notify_all();
        }
    }

    /// The Beta updates switch. Turning it off takes back an offered beta, and never downgrades.
    pub fn set_beta(&self, beta: bool) -> Result<()> {
        settings::save_beta_updates(&self.settings, beta)?;
        let mut inner = self.inner();
        inner.status.beta = beta;
        let offers_beta = |p: &Arc<dyn Package>| Version::parse(&p.version()).is_ok_and(|v| !v.pre.is_empty());
        if !beta && !inner.relaunch_due && inner.package.as_ref().is_some_and(offers_beta) {
            inner.forget();
        }
        self.publish(&inner);
        drop(inner);
        self.check();
        Ok(())
    }

    /// Does the piece of work that is due. False: none is.
    pub fn step(&self) -> bool {
        let mut inner = self.inner();
        // an installed release waits for its relaunch: there is nothing left to find
        if inner.relaunch_due {
            if self.hub.busy().is_some() {
                return false;
            }
            inner.relaunch_due = false;
            drop(inner);
            match self.source.relaunch() {
                Ok(()) => self.hub.quit(),
                Err(e) => self.failed("Installed, but couldn't restart Nightcap", &e),
            }
            return true;
        }
        if inner.check_due {
            inner.check_due = false;
            inner.status.checking = true;
            let beta = inner.status.beta;
            self.publish(&inner);
            drop(inner);
            let found = self.source.check(beta);
            self.found(beta, found);
            return true;
        }
        if !inner.wanted {
            return false;
        }
        let Some(package) = inner.package.clone() else { return false };
        if let Some(game) = self.hub.busy() {
            inner.status.install = Some(Install::Waiting { game });
            self.publish(&inner);
            return false;
        }
        match inner.bytes.clone() {
            None => {
                inner.status.install = Some(Install::Downloading);
                self.publish(&inner);
                drop(inner);
                log::info!("downloading Nightcap {}", package.version());
                match package.download() {
                    Ok(bytes) => {
                        let mut inner = self.inner();
                        // not if a check or the switch changed the offer meanwhile
                        if inner.package.as_ref().is_some_and(|p| p.version() == package.version()) {
                            inner.bytes = Some(Arc::new(bytes));
                        }
                    }
                    Err(e) => self.failed("Couldn't download the update", &e),
                }
            }
            Some(bytes) => {
                inner.status.install = Some(Install::Installing);
                self.publish(&inner);
                drop(inner);
                log::info!("installing Nightcap {}", package.version());
                match package.install(&bytes) {
                    Ok(()) => {
                        let mut inner = self.inner();
                        inner.wanted = false;
                        inner.bytes = None;
                        inner.relaunch_due = true;
                    }
                    Err(e) => self.failed("Couldn't install the update", &e),
                }
            }
        }
        true
    }

    fn failed(&self, what: &str, error: &anyhow::Error) {
        log::error!("{what}: {error:#}");
        let mut inner = self.inner();
        inner.wanted = false;
        inner.bytes = None;
        inner.status.install = None;
        inner.status.error = Some(format!("{what}. The log says why."));
        self.publish(&inner);
    }

    fn found(&self, beta: bool, found: Result<Option<Arc<dyn Package>>>) {
        let mut inner = self.inner();
        // the switch was turned meanwhile: the other feed is checked next
        if beta != inner.status.beta {
            return;
        }
        inner.status.checking = inner.check_due;
        inner.status.checked = true;
        let mut announce = None;
        match found {
            Ok(Some(package)) => {
                let version = package.version();
                if inner.status.available.as_ref() != Some(&version) {
                    inner.bytes = None;
                    log::info!("Nightcap {version} is available");
                }
                inner.status.available = Some(version.clone());
                inner.status.error = None;
                inner.package = Some(package);
                announce = Some(version);
            }
            Ok(None) => {
                inner.forget();
                inner.status.error = None;
            }
            Err(e) => {
                log::warn!("can't check for updates: {e:#}");
                inner.status.error = Some("Couldn't check for updates. The log says why.".into());
            }
        }
        self.publish(&inner);
        drop(inner);
        if let Some(version) = announce {
            self.announce(&version);
        }
    }

    /// One notification per version, across starts.
    fn announce(&self, version: &str) {
        if settings::load_updates(&self.settings).is_ok_and(|u| u.notified.as_deref() == Some(version)) {
            return;
        }
        log::info!("notifying about Nightcap {version}");
        self.hub.announce(
            format!("Nightcap {version} is available"),
            "Install it from the tray icon's menu, or under About & updates.".into(),
        );
        if let Err(e) = settings::save_update_notified(&self.settings, version) {
            log::warn!("can't remember that {version} was announced: {e:#}");
        }
    }

    /// Works until Nightcap quits.
    pub fn run(&self) {
        while !self.hub.quitting() {
            if !self.step() {
                let inner = self.inner();
                drop(self.wake.wait_timeout(inner, TICK).unwrap_or_else(PoisonError::into_inner));
            }
        }
    }
}

impl Inner {
    /// Nothing is offered (any more).
    fn forget(&mut self) {
        self.package = None;
        self.bytes = None;
        self.wanted = false;
        self.status.available = None;
        self.status.install = None;
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;
    use crate::hub::Event;

    #[test]
    fn beta_updates_read_beta_json_and_releases_latest_json() {
        assert_eq!(feed(None, false), "https://github.com/nicojeske/nightcap/releases/latest/download/latest.json");
        assert_eq!(feed(None, true), "https://github.com/nicojeske/nightcap/releases/download/feeds/beta.json");
        assert_eq!(feed(Some("http://127.0.0.1:1/"), false), "http://127.0.0.1:1/latest.json");
        assert_eq!(feed(Some("http://127.0.0.1:1"), true), "http://127.0.0.1:1/beta.json");
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn only_a_newer_version_is_offered() {
        assert!(offered(&v("0.2.0"), &v("0.3.0"), false));
        assert!(!offered(&v("0.3.0"), &v("0.3.0"), false));
        // Beta updates were turned off on a beta build: it stays until a newer release arrives
        assert!(!offered(&v("0.3.0-beta.1"), &v("0.2.0"), false));
        assert!(offered(&v("0.3.0-beta.1"), &v("0.3.0"), false));
        assert!(offered(&v("0.3.0-beta.1"), &v("0.3.0-beta.2"), true));
        assert!(!offered(&v("0.3.0-beta.2"), &v("0.3.0-beta.1"), true));
    }

    /// A feed per channel, what was downloaded and installed, and how often the app was started again.
    #[derive(Default)]
    struct Fake {
        latest: Mutex<Option<&'static str>>,
        beta: Mutex<Option<&'static str>>,
        log: Arc<Mutex<Vec<String>>>,
        /// What a download does meanwhile (a Game starting).
        during_download: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        broken: Mutex<bool>,
    }

    struct FakePackage {
        version: &'static str,
        fake: Arc<Fake>,
    }

    impl Source for Arc<Fake> {
        fn check(&self, beta: bool) -> Result<Option<Arc<dyn Package>>> {
            if *self.broken.lock().unwrap() {
                bail!("no network");
            }
            let feed = if beta { &self.beta } else { &self.latest };
            let version = *feed.lock().unwrap();
            self.say(format!("check beta={beta}"));
            Ok(version.map(|version| Arc::new(FakePackage { version, fake: self.clone() }) as Arc<dyn Package>))
        }

        fn relaunch(&self) -> Result<()> {
            self.say("relaunch");
            Ok(())
        }
    }

    impl Fake {
        fn say(&self, line: impl Into<String>) {
            self.log.lock().unwrap().push(line.into());
        }

        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.log.lock().unwrap())
        }
    }

    impl Package for FakePackage {
        fn version(&self) -> String {
            self.version.into()
        }

        fn download(&self) -> Result<Vec<u8>> {
            self.fake.say(format!("download {}", self.version));
            if let Some(meanwhile) = self.fake.during_download.lock().unwrap().take() {
                meanwhile();
            }
            Ok(self.version.into())
        }

        fn install(&self, bytes: &[u8]) -> Result<()> {
            self.fake.say(format!("install {}", String::from_utf8_lossy(bytes)));
            Ok(())
        }
    }

    struct World {
        hub: Arc<Hub>,
        fake: Arc<Fake>,
        updates: Updates,
        announced: Arc<Mutex<Vec<String>>>,
        dir: tempfile::TempDir,
    }

    impl World {
        fn new(latest: Option<&'static str>) -> World {
            let dir = tempfile::tempdir().unwrap();
            World::in_dir(dir, latest, true)
        }

        /// A Nightcap started with the settings in `dir`.
        fn in_dir(dir: tempfile::TempDir, latest: Option<&'static str>, supported: bool) -> World {
            let hub = Arc::new(Hub::default());
            let announced = Arc::new(Mutex::new(vec![]));
            let seen = announced.clone();
            hub.observe(move |e| {
                if let Event::Announce { title, .. } = e {
                    seen.lock().unwrap().push(title);
                }
            });
            let fake = Arc::new(Fake::default());
            *fake.latest.lock().unwrap() = latest;
            let settings = dir.path().join("settings.json");
            let updates = Updates::new(hub.clone(), Box::new(fake.clone()), settings, supported);
            World { hub, fake, updates, announced, dir }
        }

        fn run(&self) {
            while self.updates.step() {}
        }

        fn status(&self) -> UpdateStatus {
            self.hub.status().update
        }

        fn announced(&self) -> Vec<String> {
            self.announced.lock().unwrap().clone()
        }
    }

    #[test]
    fn a_start_checks_once_and_offers_what_it_finds_without_installing() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.run();
        assert_eq!(world.fake.take(), ["check beta=false"]);
        let status = world.status();
        assert_eq!((status.available.as_deref(), status.install), (Some("0.3.0"), None));
        assert!(status.checked && !status.checking);
    }

    #[test]
    fn each_version_is_announced_once_across_starts_and_checks() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.updates.check();
        world.run();
        assert_eq!(world.announced(), ["Nightcap 0.3.0 is available"]);
        let again = World::in_dir(world.dir, Some("0.3.0"), true);
        again.run();
        assert!(again.announced().is_empty());
        assert_eq!(again.status().available.as_deref(), Some("0.3.0"));
        *again.fake.latest.lock().unwrap() = Some("0.4.0");
        again.updates.check();
        again.run();
        assert_eq!(again.announced(), ["Nightcap 0.4.0 is available"]);
    }

    #[test]
    fn a_click_downloads_installs_and_starts_the_new_version() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.fake.take();
        world.updates.install();
        world.run();
        assert_eq!(world.fake.take(), ["download 0.3.0", "install 0.3.0", "relaunch"]);
        assert!(world.hub.quitting());
    }

    #[test]
    fn a_click_while_a_game_runs_waits_until_it_closes_and_its_recording_is_written() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.fake.take();
        world.hub.set_any_game(Some("Portal 2"));
        world.hub.recording_started(620, "Portal 2");
        world.updates.install();
        world.run();
        assert_eq!(world.status().install, Some(Install::Waiting { game: "Portal 2".into() }));
        // the Game has closed, the Recording is still being written
        world.hub.set_any_game(None);
        world.run();
        assert!(world.fake.take().is_empty());
        world.hub.recording_ended();
        world.run();
        assert_eq!(world.fake.take(), ["download 0.3.0", "install 0.3.0", "relaunch"]);
    }

    #[test]
    fn a_game_without_a_recording_holds_the_install_too() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.fake.take();
        world.hub.set_any_game(Some("Skipped"));
        world.updates.install();
        world.run();
        assert!(world.fake.take().is_empty());
    }

    #[test]
    fn a_game_that_starts_during_the_download_holds_the_install() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.fake.take();
        let hub = world.hub.clone();
        *world.fake.during_download.lock().unwrap() = Some(Box::new(move || hub.set_any_game(Some("Portal 2"))));
        world.updates.install();
        world.run();
        assert_eq!(world.fake.take(), ["download 0.3.0"]);
        assert_eq!(world.status().install, Some(Install::Waiting { game: "Portal 2".into() }));
        world.hub.set_any_game(None);
        world.run();
        assert_eq!(world.fake.take(), ["install 0.3.0", "relaunch"]);
    }

    #[test]
    fn the_new_version_is_only_started_once_no_game_runs() {
        let world = World::new(Some("0.3.0"));
        world.run();
        world.updates.install();
        world.updates.step(); // download
        world.updates.step(); // install
        world.hub.set_any_game(Some("Portal 2"));
        world.fake.take();
        world.run();
        assert!(world.fake.take().is_empty() && !world.hub.quitting());
        world.hub.set_any_game(None);
        world.run();
        assert_eq!(world.fake.take(), ["relaunch"]);
    }

    #[test]
    fn turning_beta_updates_on_and_off_checks_the_other_feed_and_drops_an_offered_beta() {
        let world = World::new(None);
        *world.fake.beta.lock().unwrap() = Some("0.4.0-beta.1");
        world.run();
        world.updates.set_beta(true).unwrap();
        world.run();
        assert_eq!(world.status().available.as_deref(), Some("0.4.0-beta.1"));
        assert!(world.status().beta);
        world.hub.set_any_game(Some("Portal 2"));
        world.updates.install();
        world.run();
        world.updates.set_beta(false).unwrap();
        assert_eq!((world.status().available, world.status().install), (None, None));
        world.hub.set_any_game(None);
        world.run();
        assert_eq!(world.fake.take(), ["check beta=false", "check beta=true", "check beta=false"]);
        // and the switch is remembered
        world.updates.set_beta(true).unwrap();
        let again = World::in_dir(world.dir, None, true);
        again.run();
        assert_eq!(again.fake.take(), ["check beta=true"]);
    }

    #[test]
    fn a_failed_check_says_so_and_keeps_what_was_found() {
        let world = World::new(Some("0.3.0"));
        world.run();
        *world.fake.broken.lock().unwrap() = true;
        world.updates.check();
        world.run();
        let status = world.status();
        assert_eq!(status.available.as_deref(), Some("0.3.0"));
        assert_eq!(status.error.as_deref(), Some("Couldn't check for updates. The log says why."));
    }

    #[test]
    fn a_build_that_cant_update_itself_never_checks() {
        let world = World::in_dir(tempfile::tempdir().unwrap(), Some("0.3.0"), false);
        world.updates.check();
        world.updates.install();
        world.run();
        assert!(world.fake.take().is_empty());
        assert!(!world.status().supported);
    }

    #[test]
    fn betas_are_offered_only_with_beta_updates_on() {
        assert!(!offered(&v("0.2.0"), &v("0.3.0-beta.1"), false));
        assert!(offered(&v("0.2.0"), &v("0.3.0-beta.1"), true));
    }
}
