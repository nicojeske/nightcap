//! The Tauri shell of the main process: the tray icon, the settings window (made when opened, destroyed
//! when closed) and the desktop notifications. It shows the hub and runs the recorder beside itself.

mod commands;
mod tray_icon;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter as _, Manager as _, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt as _;

use crate::feedback;
use crate::hub::{Event, Hub, Section};
use crate::update::{self, Updates, plugin::PluginSource};

/// The files the window reads, changes and opens.
pub struct Files {
    pub settings: PathBuf,
    /// The Steam installation, if one is set or found.
    pub steam_root: Option<PathBuf>,
    pub log: PathBuf,
}

/// What the window should show: a section, and in it a warning's card.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct View {
    pub section: Section,
    pub warning: Option<String>,
}

pub(crate) struct Shell {
    pub hub: Arc<Hub>,
    pub files: Files,
    /// Where a window that is being made should start.
    pub view: Mutex<Option<View>>,
}

const WINDOW: &str = "main";

/// Runs the shell on this thread and `recorder` on its own, until the recorder ends: when the hub is told
/// to quit (the tray's Quit, `nightcap quit`) or on a signal.
pub fn run(hub: Arc<Hub>, files: Files, recorder: impl FnOnce(&Hub) -> Result<()> + Send + 'static) -> Result<()> {
    let failed = Arc::new(Mutex::new(None));
    let (ended, shown) = (failed.clone(), hub.clone());
    configure_webkit();
    #[cfg(target_os = "linux")]
    name_the_windows();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Shell { hub: hub.clone(), files, view: Mutex::default() })
        .invoke_handler(commands::handler())
        .setup(move |app| {
            // without a tray Nightcap still records, and a second launch still opens the window
            match tray_icon::create(app.handle(), &shown) {
                Ok(()) => {}
                Err(e) => log::error!("no tray icon: {e}"),
            }
            watch(app.handle().clone(), &shown);
            start_updates(app.handle(), &shown)?;
            let (app, hub) = (app.handle().clone(), shown.clone());
            thread::Builder::new().name("recorder".into()).spawn(move || {
                let result = recorder(&hub);
                hub.recorder_stopped();
                let code = i32::from(result.is_err());
                *ended.lock().unwrap_or_else(PoisonError::into_inner) = result.err();
                // let the reply to `nightcap quit` leave before the process does
                thread::sleep(Duration::from_millis(100));
                app.exit(code);
            })?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("starting the tray and window")?;
    app.run_return(|_, event| {
        // closing the last window must not quit: Nightcap stays in the tray
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            api.prevent_exit();
        }
    });
    let error = failed.lock().unwrap_or_else(PoisonError::into_inner).take();
    error.map_or(Ok(()), |e| Err(anyhow!(e)))
}

/// Follows the hub: the tray, the window and the notifications.
fn watch(app: AppHandle, hub: &Hub) {
    let handle = app.clone();
    hub.observe(move |event| match event {
        Event::Changed => {
            tray_icon::refresh(&handle);
            let _ = handle.emit("changed", ());
        }
        Event::Notify(w) => notify(&handle, w.title, w.body),
        Event::Announce { title, body } => notify(&handle, title, body),
        Event::Open => open_window(&handle, None),
        Event::Marker(marked) => {
            let shell = handle.state::<Shell>();
            if shell.hub.hotkeys().is_none_or(|h| h.sound()) {
                feedback::play(marked);
            }
            if marked {
                tray_icon::flash(&handle);
            }
        }
    });
    // the menu's "how long" moves on by itself
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(10));
            tray_icon::refresh(&app);
        }
    });
}

fn notify(app: &AppHandle, title: String, body: String) {
    // off the caller's thread: a notification server may take its time
    let app = app.clone();
    thread::spawn(move || {
        if let Err(e) = app.notification().builder().title(&title).body(&body).show() {
            log::warn!("no notification: {e}");
        }
    });
}

/// Checks for a newer version, and installs it when asked to.
fn start_updates(app: &AppHandle, hub: &Arc<Hub>) -> Result<(), std::io::Error> {
    let feeds = std::env::var(update::FEEDS_ENV).ok();
    // Windows: the installed app (or a test's copy); Linux: only the AppImage can be replaced
    #[cfg(target_os = "linux")]
    let appimage = app.env().appimage.is_some();
    #[cfg(not(target_os = "linux"))]
    let appimage = false;
    let supported = cfg!(windows) || appimage || feeds.is_some();
    let source = PluginSource::new(app.clone(), feeds);
    let settings = app.state::<Shell>().files.settings.clone();
    let updates = Arc::new(Updates::new(hub.clone(), Box::new(source), settings, supported));
    hub.set_updates(updates.clone());
    thread::Builder::new().name("updates".into()).spawn(move || updates.run())?;
    Ok(())
}

/// Shows the window, making it if it was closed.
pub(crate) fn open_window(app: &AppHandle, view: Option<View>) {
    let app = app.clone();
    // not on the caller's thread: making a window from an event handler deadlocks on Windows
    thread::spawn(move || {
        if let Some(window) = app.get_webview_window(WINDOW) {
            if let Some(view) = view {
                let _ = app.emit("navigate", view);
            }
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
            return;
        }
        *app.state::<Shell>().view.lock().unwrap_or_else(PoisonError::into_inner) = view;
        let built = WebviewWindowBuilder::new(&app, WINDOW, WebviewUrl::App("index.html".into()))
            .title("Nightcap")
            .inner_size(820.0, 580.0)
            .min_inner_size(720.0, 480.0)
            .background_color(tauri::window::Color(0x23, 0x26, 0x29, 0xff))
            // the title bar and, on Linux, the dropdowns' popups, as dark as the page
            .theme(Some(tauri::Theme::Dark))
            .build();
        match built {
            // else Windows leaves a new window behind the Game in front
            Ok(window) => drop(window.set_focus()),
            Err(e) => log::error!("can't open the window: {e}"),
        }
    });
}

/// WebKitGTK's DMA-BUF renderer crashes on NVIDIA under Wayland ("Error 71"); turning NVIDIA's explicit sync
/// off avoids that and keeps it, elsewhere the renderer goes. As SteamReplay does.
#[cfg(target_os = "linux")]
fn configure_webkit() {
    use std::env;
    if env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some() {
        return;
    }
    let wayland = env::var_os("WAYLAND_DISPLAY").is_some();
    let nvidia = std::path::Path::new("/proc/driver/nvidia/version").exists();
    let (name, set) = match wayland && nvidia {
        true => ("__NV_DISABLE_EXPLICIT_SYNC", env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_none()),
        false => ("WEBKIT_DISABLE_DMABUF_RENDERER", true),
    };
    if set {
        // SAFETY: only the main thread and the command listener run, and neither reads the environment now
        unsafe { env::set_var(name, "1") };
    }
}

#[cfg(not(target_os = "linux"))]
fn configure_webkit() {}

/// The window's Wayland app id, which GTK takes from the program's name: with it the desktop finds Nightcap's
/// desktop file, and so its icon.
#[cfg(target_os = "linux")]
fn name_the_windows() {
    unsafe extern "C" {
        fn g_set_prgname(name: *const std::ffi::c_char);
    }
    // SAFETY: glib's function, linked with GTK; it copies the string
    unsafe { g_set_prgname(c"de.nicojeske.nightcap".as_ptr()) };
}
