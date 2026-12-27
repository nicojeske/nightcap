//! What the window asks of the main process.

use std::path::Path;
use std::sync::PoisonError;

use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt as _;

use super::{Shell, View};
use crate::config::AudioSettings;
use crate::devices::{self, Devices};
use crate::games;
use crate::ipc::Status;
use crate::settings;

pub(super) fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![state, take_view, audio, set_audio, audio_devices, games, set_skipped, open_log, open_root]
}

/// Opens a file or folder with the desktop's own program.
pub(super) fn open(app: &AppHandle, path: &Path) {
    if let Err(e) = app.opener().open_path(path.to_string_lossy(), None::<&str>) {
        log::warn!("can't open {}: {e}", path.display());
    }
}

#[derive(Serialize)]
struct Window {
    status: Status,
    version: &'static str,
    /// The folder Recordings go into.
    root: String,
}

#[tauri::command]
fn state(shell: State<Shell>) -> Window {
    let root = shell.files.root.display().to_string();
    Window { status: shell.hub.status(), version: env!("CARGO_PKG_VERSION"), root }
}

/// Where this new window should start.
#[tauri::command]
fn take_view(shell: State<Shell>) -> Option<View> {
    shell.view.lock().unwrap_or_else(PoisonError::into_inner).take()
}

#[tauri::command]
fn audio(shell: State<Shell>) -> Result<AudioSettings, String> {
    settings::load_audio(&shell.files.settings).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn set_audio(shell: State<Shell>, audio: AudioSettings) -> Result<(), String> {
    settings::save_audio(&shell.files.settings, &audio).map_err(|e| {
        log::error!("can't save the settings: {e:#}");
        format!("{e:#}")
    })
}

#[tauri::command]
async fn audio_devices() -> Result<Devices, String> {
    tauri::async_runtime::spawn_blocking(devices::list).await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct Games {
    games: Vec<games::Game>,
    /// Whether a Game's row offers to keep Nightcap out of it (the layer is Linux's).
    anti_cheat_opt_out: bool,
}

/// The Games list; with a `search`, the whole library's matches.
#[tauri::command]
async fn games(shell: State<'_, Shell>, search: String) -> Result<Games, String> {
    let steam = shell.files.steam_root.clone();
    #[cfg(windows)]
    let steam = steam.or_else(crate::windows::registry::steam_path);
    let settings = shell.files.settings.clone();
    // off the window's thread: it reads through Steam's files
    let games = tauri::async_runtime::spawn_blocking(move || {
        let skipped = settings::load_skipped(&settings)?;
        let skipped: Vec<u32> = skipped.into_iter().collect();
        Ok::<_, anyhow::Error>(games::list(steam.as_deref(), &skipped, &search))
    });
    let games = games.await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"))?;
    Ok(Games { games, anti_cheat_opt_out: cfg!(target_os = "linux") })
}

#[tauri::command]
fn set_skipped(shell: State<Shell>, appid: u32, skipped: bool) -> Result<(), String> {
    settings::set_skipped(&shell.files.settings, appid, skipped).map_err(|e| {
        log::error!("can't save the settings: {e:#}");
        format!("{e:#}")
    })
}

#[tauri::command]
fn open_log(app: AppHandle, shell: State<Shell>) {
    open(&app, &shell.files.log);
}

#[tauri::command]
fn open_root(app: AppHandle, shell: State<Shell>) {
    open(&app, &shell.files.root);
}
