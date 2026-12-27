//! Tauri's updater as the [`Source`]: it reads a feed, verifies the download's signature against the public
//! key in `tauri.conf.json` and installs it (the NSIS installer on Windows, the replaced AppImage on Linux).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
#[cfg(target_os = "linux")]
use tauri::Manager as _;
use tauri::{AppHandle, Runtime, async_runtime};
use tauri_plugin_updater::{Update, UpdaterExt as _};

use super::{Package, Source, feed, offered};

const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// So that a stalled download doesn't hold up later checks for good.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub struct PluginSource<R: Runtime> {
    app: AppHandle<R>,
    /// In place of the public feeds (tests).
    feeds: Option<String>,
    /// The file an install replaces, if not the running AppImage (tests).
    appimage: Option<PathBuf>,
}

impl<R: Runtime> PluginSource<R> {
    pub fn new(app: AppHandle<R>, feeds: Option<String>) -> PluginSource<R> {
        PluginSource { app, feeds, appimage: None }
    }

    pub fn replacing(mut self, appimage: PathBuf) -> PluginSource<R> {
        self.appimage = Some(appimage);
        self
    }
}

impl<R: Runtime> Source for PluginSource<R> {
    fn check(&self, beta: bool) -> Result<Option<Arc<dyn Package>>> {
        // the plugin takes the first that answers: with no beta.json (before the first release) the releases' feed
        let channels = if beta { &[true, false][..] } else { &[false] };
        let parse = |&beta| {
            let url = feed(self.feeds.as_deref(), beta);
            url.parse().with_context(|| format!("the feed's address {url}"))
        };
        let urls = channels.iter().map(parse).collect::<Result<Vec<_>>>()?;
        let mut builder = self
            .app
            .updater_builder()
            .endpoints(urls)?
            .timeout(CHECK_TIMEOUT)
            .version_comparator(move |current, release| offered(&current, &release.version, beta))
            // Windows: the plugin would have the installer start the new version with this process's own
            // arguments; started without any, it is Nightcap as after a login, in the tray
            .restart_after_install(false)
            .installer_arg("/R");
        if let Some(appimage) = &self.appimage {
            builder = builder.executable_path(appimage);
        }
        let updater = builder.build()?;
        let update = async_runtime::block_on(updater.check())?;
        Ok(update.map(|mut update| {
            update.timeout = Some(DOWNLOAD_TIMEOUT);
            Arc::new(update) as Arc<dyn Package>
        }))
    }

    fn relaunch(&self) -> Result<()> {
        // an AppImage is started by its file: the running binary is in the old one's mount
        #[cfg(target_os = "linux")]
        let (appimage, appdir) = (self.app.env().appimage, self.app.env().appdir);
        #[cfg(not(target_os = "linux"))]
        let (appimage, appdir): (Option<std::ffi::OsString>, Option<std::ffi::OsString>) = (None, None);
        let exe = match appimage {
            Some(appimage) => PathBuf::from(appimage),
            None => std::env::current_exe().context("finding Nightcap's own binary")?,
        };
        let mut command = Command::new(&exe);
        command.arg("--after-update").stdin(Stdio::null());
        if let Some(appdir) = appdir {
            command.env_clear().envs(outside(std::env::vars_os(), &PathBuf::from(appdir)));
        }
        // a Ctrl+C meant for this process isn't for the new one
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().with_context(|| format!("starting {}", exe.display()))?;
        Ok(())
    }
}

impl Package for Update {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn download(&self) -> Result<Vec<u8>> {
        Ok(async_runtime::block_on(Update::download(self, |_, _| {}, || {}))?)
    }

    fn install(&self, bytes: &[u8]) -> Result<()> {
        Ok(Update::install(self, bytes)?)
    }
}

/// The environment without what points into the old AppImage's mount: what its runtime sets, and the
/// entries its start script put before the system's in the search paths.
#[cfg(unix)]
fn outside(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    appdir: &std::path::Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vars.filter(|(name, _)| !["APPIMAGE", "APPDIR", "ARGV0", "OWD"].iter().any(|set| name == set))
        .filter_map(|(name, value)| {
            let entries: Vec<_> = std::env::split_paths(&value).collect();
            if !entries.iter().any(|e| e.starts_with(appdir)) {
                return Some((name, value));
            }
            let kept = entries.into_iter().filter(|e| !e.starts_with(appdir) && !e.as_os_str().is_empty());
            let value = std::env::join_paths(kept).ok()?;
            (!value.is_empty()).then_some((name, value))
        })
        .collect()
}

#[cfg(windows)]
fn outside(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    _appdir: &std::path::Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vars.collect()
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn the_new_version_gets_nothing_of_the_old_ones_mount() {
        let vars = [
            ("APPIMAGE", "/home/a/Nightcap.AppImage"),
            ("APPDIR", "/tmp/.mount_old"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_old/usr/lib:/opt/lib:"),
            ("GTK_PATH", "/tmp/.mount_old/usr/lib/gtk"),
            ("HOME", "/home/a"),
            ("LS_COLORS", "di=1:ln=2"),
        ]
        .map(|(name, value)| (name.into(), value.into()));
        let kept = outside(vars.into_iter(), Path::new("/tmp/.mount_old"));
        let expected = [("LD_LIBRARY_PATH", "/opt/lib"), ("HOME", "/home/a"), ("LS_COLORS", "di=1:ln=2")];
        assert_eq!(kept, expected.map(|(name, value)| (name.into(), value.into())));
    }
}
