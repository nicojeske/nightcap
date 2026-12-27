//! The tray icon and its native menu, drawn from [`crate::tray`].

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager as _, Wry};

use super::{Shell, View, open_window};
use crate::hub::{Hub, Section};
use crate::tray::{Icon, Tray, tray};

const ID: &str = "nightcap";
/// How long the icon flashes.
const FLASH: Duration = Duration::from_millis(600);
/// The menu ids of warning lines: this plus the warning's id.
const WARNING: &str = "warning:";
/// The menu id of "Don't record <Game>": this plus the appid.
const SKIP: &str = "skip:";

/// What the tray shows now, to leave it alone while nothing changes.
#[derive(Default)]
struct Shown(Mutex<Option<Tray>>);

fn image(icon: Icon) -> tauri::Result<Image<'static>> {
    Image::from_bytes(match icon {
        Icon::Idle => include_bytes!("../../icons/tray-idle.png"),
        Icon::Recording => include_bytes!("../../icons/tray-recording.png"),
        Icon::Warning => include_bytes!("../../icons/tray-warning.png"),
    })
}

fn menu(app: &AppHandle, view: &Tray) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::new(app, &view.status_line, false, None::<&str>)?)?;
    for (id, line) in &view.warnings {
        menu.append(&MenuItem::with_id(app, format!("{WARNING}{id}"), line, true, None::<&str>)?)?;
    }
    if let Some((line, clickable)) = &view.update {
        menu.append(&MenuItem::with_id(app, "update", line, *clickable, None::<&str>)?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if let Some((appid, line)) = &view.skip {
        menu.append(&MenuItem::with_id(app, format!("{SKIP}{appid}"), line, true, None::<&str>)?)?;
    }
    menu.append(&MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "log", "Open log", true, None::<&str>)?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Quit Nightcap", true, None::<&str>)?)?;
    Ok(menu)
}

pub(super) fn create(app: &AppHandle, hub: &Hub) -> tauri::Result<()> {
    let view = tray(&hub.status());
    TrayIconBuilder::with_id(ID)
        .icon(image(view.icon)?)
        // on Linux the tooltip's heading; Windows shows only the tooltip
        .title("Nightcap")
        .tooltip(&view.tooltip)
        .menu(&menu(app, &view)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| clicked(app, event.id().as_ref()))
        .on_tray_icon_event(|icon, event| {
            // Windows reports the press too
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                open_window(icon.app_handle(), None);
            }
        })
        .build(app)?;
    app.manage(Shown(Mutex::new(Some(view))));
    Ok(())
}

fn clicked(app: &AppHandle, id: &str) {
    let shell = app.state::<Shell>();
    match id {
        "settings" => open_window(app, None),
        "update" => {
            if let Some(updates) = shell.hub.updates() {
                updates.install();
            }
        }
        "log" => super::commands::open(app, &shell.files.log),
        "quit" => shell.hub.quit(),
        _ if let Some(appid) = id.strip_prefix(SKIP).and_then(|a| a.parse().ok()) => {
            shell.hub.skip(&shell.files.settings, appid);
        }
        _ => {
            let Some(warning) = id.strip_prefix(WARNING) else { return };
            open_window(app, Some(View { section: Section::Status, warning: Some(warning.into()) }));
        }
    }
}

/// The icon with a white ring for a moment: a Marker was set.
pub(super) fn flash(app: &AppHandle) {
    set_icon(app, Image::from_bytes(include_bytes!("../../icons/tray-flash.png")));
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(FLASH);
        let icon = tray(&app.state::<Shell>().hub.status()).icon;
        set_icon(&app, image(icon));
    });
}

fn set_icon(app: &AppHandle, image: tauri::Result<Image<'static>>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(icon) = handle.tray_by_id(ID) else { return };
        if let Err(e) = image.and_then(|image| icon.set_icon(Some(image))) {
            log::warn!("can't redraw the tray icon: {e}");
        }
    });
}

/// Redraws what changed.
pub(super) fn refresh(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(icon) = handle.tray_by_id(ID) else { return };
        let view = tray(&handle.state::<Shell>().hub.status());
        let shown = handle.state::<Shown>();
        let mut shown = shown.0.lock().unwrap_or_else(PoisonError::into_inner);
        let old = shown.as_ref();
        if old == Some(&view) {
            return;
        }
        let drawn = (|| {
            if old.map(|o| o.icon) != Some(view.icon) {
                icon.set_icon(Some(image(view.icon)?))?;
            }
            icon.set_tooltip(Some(&view.tooltip))?;
            icon.set_menu(Some(menu(&handle, &view)?))
        })();
        match drawn {
            Ok(()) => *shown = Some(view),
            Err(e) => log::warn!("can't redraw the tray icon: {e}"),
        }
    });
}
