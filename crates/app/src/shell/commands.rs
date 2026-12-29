//! What the window asks of the main process.

use std::path::Path;
use std::sync::PoisonError;

use serde::Serialize;
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_dialog::DialogExt as _;
use tauri_plugin_opener::OpenerExt as _;

use super::{Shell, View};
use crate::audio::voice_apps_among;
use crate::autostart;
use crate::buffer::{self, Buffer};
use crate::config::{AudioSettings, BufferPrefs, Paths, VideoPrefs};
use crate::devices::{self, Devices};
use crate::games;
use crate::hotkey::Hotkey;
use crate::ipc::Status;
use crate::markers::key;
use crate::removal::Footage;
use crate::settings;
use crate::update::Updates;
use crate::video_info::{self, VideoInfo};

pub(super) fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        state,
        take_view,
        check_update,
        install_update,
        set_beta_updates,
        video,
        set_video,
        audio,
        set_audio,
        clean_mic,
        set_clean_mic,
        audio_devices,
        games,
        set_skipped,
        open_log,
        open_root,
        follow_warning,
        marker,
        set_marker_hotkey,
        confirm_marker_hotkey,
        set_marker_sound,
        buffer,
        buffer_preview,
        set_buffer_limits,
        pick_folder,
        change_root,
        about,
        set_autostart,
        remove_nightcap,
        voice_found,
        finish_checklist
    ]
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
    /// The first-run checklist isn't done with.
    checklist: bool,
    /// The chosen codec and quality; None if the settings can't be read.
    video: Option<VideoPrefs>,
    /// None while Nightcap is still starting.
    marker: Option<key::State>,
}

#[tauri::command]
fn state(shell: State<Shell>) -> Window {
    let done = settings::load_checklist_done(&shell.files.settings).unwrap_or_else(|e| {
        log::warn!("{e:#}");
        false
    });
    let video = settings::load_video(&shell.files.settings).inspect_err(|e| log::warn!("{e:#}")).ok();
    let marker = shell.hub.hotkeys().map(|h| h.state());
    Window { status: shell.hub.status(), version: env!("CARGO_PKG_VERSION"), checklist: !done, video, marker }
}

/// Done: the checklist is never shown again.
#[tauri::command]
fn finish_checklist(shell: State<Shell>) -> Result<(), String> {
    settings::save_checklist_done(&shell.files.settings).map_err(|e| {
        log::error!("can't save the settings: {e:#}");
        format!("{e:#}")
    })?;
    shell.hub.changed();
    Ok(())
}

/// The voice-chat apps playing sound now.
#[tauri::command]
async fn voice_found(shell: State<'_, Shell>) -> Result<Vec<String>, String> {
    let audio = settings::load_audio(&shell.files.settings).map_err(|e| format!("{e:#}"))?;
    let devices = audio_devices().await?;
    Ok(voice_apps_among(&devices.apps, &audio.voice_apps))
}

fn updates(shell: &Shell) -> Result<&std::sync::Arc<Updates>, String> {
    shell.hub.updates().ok_or_else(|| "Nightcap is still starting".into())
}

#[tauri::command]
fn check_update(shell: State<Shell>) -> Result<(), String> {
    updates(&shell)?.check();
    Ok(())
}

#[tauri::command]
fn install_update(shell: State<Shell>) -> Result<(), String> {
    updates(&shell)?.install();
    Ok(())
}

#[tauri::command]
fn set_beta_updates(shell: State<Shell>, beta: bool) -> Result<(), String> {
    updates(&shell)?.set_beta(beta).map_err(|e| {
        log::error!("can't save the settings: {e:#}");
        format!("{e:#}")
    })
}

/// What the About & updates section shows.
#[derive(Serialize)]
struct About {
    autostart: bool,
    /// Nightcap removes itself here: on Linux. Windows has its uninstaller.
    removable: bool,
    /// Bytes of all the footage that can be reached.
    footage: u64,
    /// A folder with footage that can't be reached: removing it can't delete that.
    unreachable: Option<String>,
}

#[tauri::command]
async fn about(app: AppHandle) -> Result<About, String> {
    with_paths(app, |paths, shell| {
        let autostart = settings::load_autostart(&shell.files.settings)?;
        let footage = Footage::of(paths);
        let unreachable = footage.unreachable().first().map(|root| root.display().to_string());
        Ok(About { autostart, removable: cfg!(target_os = "linux"), footage: footage.bytes(), unreachable })
    })
    .await
}

#[tauri::command]
async fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
    with_paths(app, move |paths, shell| {
        settings::save_autostart(&shell.files.settings, on)?;
        autostart::apply(&paths.config_home, on)
    })
    .await
}

/// Linux: finishes the Recording, removes Nightcap from the desktop and quits.
#[tauri::command]
fn remove_nightcap(shell: State<Shell>, delete_footage: bool) {
    shell.hub.request_removal(delete_footage);
}

/// Runs `work` with where Nightcap's files are, off the window's thread.
async fn with_paths<T: Send + 'static>(
    app: AppHandle,
    work: impl FnOnce(&Paths, &Shell) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = Paths::load().map_err(|e| format!("{e:#}"))?;
        work(&paths, &app.state::<Shell>()).map_err(|e| {
            log::error!("{e:#}");
            format!("{e:#}")
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Where this new window should start.
#[tauri::command]
fn take_view(shell: State<Shell>) -> Option<View> {
    shell.view.lock().unwrap_or_else(PoisonError::into_inner).take()
}

#[tauri::command]
async fn video(shell: State<'_, Shell>) -> Result<VideoInfo, String> {
    let prefs = settings::load_video(&shell.files.settings).map_err(|e| format!("{e:#}"))?;
    let (root, recording) = (the_buffer(&shell)?.root(), shell.hub.status().recording);
    let av1 = shell.hub.status().probe.is_some_and(|p| p.av1);
    tauri::async_runtime::spawn_blocking(move || {
        let window = recording.and_then(|r| video_info::recorded_size(&root, r.appid));
        VideoInfo::new(prefs, av1, window)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_video(shell: State<Shell>, video: VideoPrefs) -> Result<(), String> {
    settings::save_video(&shell.files.settings, &video).map_err(|e| {
        log::error!("can't save the settings: {e:#}");
        format!("{e:#}")
    })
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
fn clean_mic(shell: State<Shell>) -> Result<bool, String> {
    settings::load_clean_mic(&shell.files.settings).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn set_clean_mic(shell: State<Shell>, clean: bool) -> Result<(), String> {
    settings::save_clean_mic(&shell.files.settings, clean).map_err(|e| {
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

/// The Marker hotkey section's content.
#[derive(Serialize)]
struct Marker {
    #[serde(flatten)]
    state: key::State,
    /// When `nightcap marker` last came in, Unix milliseconds.
    last_command: Option<u64>,
}

fn hotkeys(shell: &Shell) -> Result<&key::Hotkeys, String> {
    shell.hub.hotkeys().map(|h| &**h).ok_or_else(|| "Nightcap is still starting".into())
}

#[tauri::command]
fn marker(shell: State<Shell>) -> Result<Marker, String> {
    Ok(Marker { state: hotkeys(&shell)?.state(), last_command: shell.hub.last_marker_command() })
}

/// A key pressed in the window (`KeyboardEvent.code` and the modifiers held); no code: no hotkey.
#[tauri::command]
fn set_marker_hotkey(
    shell: State<Shell>,
    code: Option<String>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
) -> Result<(), String> {
    let hotkey = match code {
        None => None,
        Some(code) => Some(Hotkey::from_code(&code, ctrl, alt, shift, meta).ok_or("that key can't be a hotkey")?),
    };
    hotkeys(&shell)?.set(hotkey)
}

/// Opens the desktop's shortcut dialog and waits for it.
#[tauri::command]
async fn confirm_marker_hotkey(app: AppHandle) -> Result<(), String> {
    let confirm = move || hotkeys(&app.state::<Shell>())?.confirm();
    tauri::async_runtime::spawn_blocking(confirm).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_marker_sound(shell: State<Shell>, sound: bool) -> Result<(), String> {
    hotkeys(&shell)?.set_sound(sound);
    Ok(())
}

/// The link of the warning `id`'s button.
#[tauri::command]
fn follow_warning(app: AppHandle, shell: State<Shell>, id: String) {
    let warnings = shell.hub.status().warnings;
    let url = warnings.into_iter().find(|w| w.id == id).and_then(|w| w.action?.url);
    if let Some(url) = url
        && let Err(e) = app.opener().open_url(&url, None::<&str>)
    {
        log::warn!("can't open {url}: {e}");
    }
}

#[tauri::command]
fn open_log(app: AppHandle, shell: State<Shell>) {
    open(&app, &shell.files.log);
}

#[tauri::command]
fn open_root(app: AppHandle, shell: State<Shell>) -> Result<(), String> {
    open(&app, &the_buffer(&shell)?.root());
    Ok(())
}

fn the_buffer(shell: &Shell) -> Result<std::sync::Arc<Buffer>, String> {
    shell.hub.buffer().cloned().ok_or_else(|| "Nightcap is still starting".into())
}

/// Runs `work` with the Buffer off the window's thread: it reads and deletes files.
async fn with_buffer<T: Send + 'static>(
    app: AppHandle,
    work: impl FnOnce(&Buffer, &Shell) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let shell = app.state::<Shell>();
        let buffer = the_buffer(&shell)?;
        work(&buffer, &shell).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn buffer(app: AppHandle) -> Result<buffer::Info, String> {
    with_buffer(app, |buffer, _| Ok(buffer.info())).await
}

/// What these limits would delete.
#[tauri::command]
async fn buffer_preview(app: AppHandle, prefs: BufferPrefs) -> Result<buffer::Preview, String> {
    with_buffer(app, move |buffer, _| Ok(buffer.preview(prefs))).await
}

#[tauri::command]
async fn set_buffer_limits(app: AppHandle, prefs: BufferPrefs) -> Result<(), String> {
    with_buffer(app, move |buffer, shell| buffer.set_limits(&shell.hub, prefs)).await
}

/// The system's folder picker; None if it was closed without a choice.
#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = app.dialog().file().set_title("Where should Nightcap keep the footage?").blocking_pick_folder();
        folder.and_then(|f| f.into_path().ok()).map(|p| p.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn change_root(app: AppHandle, root: String, discard: bool) -> Result<(), String> {
    with_buffer(app, move |buffer, shell| buffer.change_root(&shell.hub, Path::new(&root), discard)).await
}
