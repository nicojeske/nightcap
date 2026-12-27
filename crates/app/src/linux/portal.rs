//! The Marker hotkey through the XDG Desktop Portal's GlobalShortcuts: Nightcap suggests a trigger, the
//! user confirms it in the desktop's dialog, and the desktop owns the binding from then on.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{MatchRule, message};

use crate::autostart::desktop_exec;
use crate::hotkey::Hotkey;
use crate::hub::Hub;
use crate::markers::key::{Binder, Kind};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
/// The id the portal knows Nightcap by, and its desktop file.
const APP_ID: &str = "de.nicojeske.nightcap";
const SHORTCUT: &str = "marker";
/// A key is taken as let go after this long, should the portal never say so.
const HELD_AT_MOST: Duration = Duration::from_secs(10);

type Vardict = HashMap<String, OwnedValue>;
type Shortcuts = Vec<(String, Vardict)>;
type Changed = Box<dyn Fn() + Send + Sync>;

struct Portal {
    hub: Arc<Hub>,
    connection: Connection,
    version: u32,
    tokens: AtomicU32,
    suggestion: Mutex<Option<Hotkey>>,
    session: Mutex<Option<OwnedObjectPath>>,
    /// The desktop's words for the bound key.
    trigger: Mutex<Option<String>>,
    held: Mutex<Option<Instant>>,
    changed: OnceLock<Changed>,
}

pub struct Binding(Arc<Portal>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The binder of this desktop's portal. Fails where there is none.
pub fn binder(hub: Arc<Hub>, data_home: &Path, exe: &Path) -> Result<Binding> {
    let connection = Connection::session().context("no session bus")?;
    // the portal knows a program that isn't a Flatpak by what it registers as, which needs a desktop file
    let written = write_desktop_file(data_home, exe).unwrap_or_else(|e| {
        log::warn!("no desktop file: {e:#}");
        false
    });
    register(&connection, written)?;
    let shortcuts = Proxy::new(&connection, PORTAL, PATH, SHORTCUTS)?;
    let version: u32 = shortcuts.get_property("version").context("no GlobalShortcuts portal")?;
    let portal = Arc::new(Portal {
        hub,
        connection,
        version,
        tokens: AtomicU32::new(0),
        suggestion: Mutex::default(),
        session: Mutex::default(),
        trigger: Mutex::default(),
        held: Mutex::default(),
        changed: OnceLock::new(),
    });
    let rule = MatchRule::builder().msg_type(message::Type::Signal).interface(SHORTCUTS)?.build();
    let signals = MessageIterator::for_match_rule(rule, &portal.connection, None)?;
    let listening = portal.clone();
    thread::Builder::new().name("portal".into()).spawn(move || {
        for signal in signals.flatten() {
            listening.signal(&signal);
        }
    })?;
    Ok(Binding(portal))
}

/// Tells the portal who this is. A desktop file written a moment ago takes the portal a moment to see.
fn register(connection: &Connection, new_file: bool) -> Result<()> {
    let registry = Proxy::new(connection, PORTAL, PATH, "org.freedesktop.host.portal.Registry")?;
    for attempt in 1.. {
        let Err(e) = registry.call_method("Register", &(APP_ID, Vardict::new())) else { break };
        if !new_file || attempt == 10 {
            log::info!("the portal didn't take Nightcap's id: {e}");
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

/// Where the desktop file's icon goes, under the data folder.
pub const ICON: &str = "icons/de.nicojeske.nightcap.png";
const ICON_PNG: &[u8] = include_bytes!("../../icons/icon.png");

/// Writes Nightcap's desktop file, and again when the program has moved, unless the system has one; true if
/// it did.
fn write_desktop_file(data_home: &Path, exe: &Path) -> Result<bool> {
    let name = format!("applications/{APP_ID}.desktop");
    let file = data_home.join(&name);
    if PathBuf::from("/usr/share").join(&name).exists() {
        return Ok(false);
    }
    let exec = desktop_exec(exe);
    // by its path: a theme's lookup would have to notice a new file first
    let icon = data_home.join(ICON);
    if !std::fs::read(&icon).is_ok_and(|installed| installed == ICON_PNG) {
        std::fs::create_dir_all(icon.parent().context("no folder")?)?;
        std::fs::write(&icon, ICON_PNG).with_context(|| format!("writing {}", icon.display()))?;
    }
    let icon = icon.display();
    let text = format!("[Desktop Entry]\nType=Application\nName=Nightcap\nExec={exec}\nIcon={icon}\nNoDisplay=true\n");
    if std::fs::read_to_string(&file).is_ok_and(|installed| installed == text) {
        return Ok(false);
    }
    let dir = file.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
    Ok(true)
}

/// The desktop's words for Nightcap's shortcut, if it is bound to a key.
fn trigger(shortcuts: &Shortcuts) -> Option<String> {
    let (_, properties) = shortcuts.iter().find(|(id, _)| id == SHORTCUT)?;
    let description = <&str>::try_from(properties.get("trigger_description")?).ok()?;
    Some(description.to_owned()).filter(|d| !d.is_empty())
}

fn shortcuts_of(results: &Vardict) -> Shortcuts {
    let list = results.get("shortcuts").and_then(|v| v.try_clone().ok());
    list.and_then(|v| Shortcuts::try_from(v).ok()).unwrap_or_default()
}

impl Portal {
    fn token(&self) -> String {
        format!("nightcap{}", self.tokens.fetch_add(1, Ordering::Relaxed))
    }

    fn shortcuts(&self) -> zbus::Result<Proxy<'static>> {
        Proxy::new(&self.connection, PORTAL, PATH, SHORTCUTS)
    }

    /// Calls a method that answers through a Request object, and waits for the answer (with a dialog, as
    /// long as the user takes). `call` gets the request's `handle_token`.
    fn request(&self, call: impl FnOnce(&Proxy, &str) -> zbus::Result<OwnedObjectPath>) -> Result<Vardict> {
        let token = self.token();
        let sender = self.connection.unique_name().context("not on a bus")?.trim_start_matches(':').replace('.', "_");
        let path = format!("{PATH}/request/{sender}/{token}");
        let request = Proxy::new(&self.connection, PORTAL, path, "org.freedesktop.portal.Request")?;
        // listen before calling, or a quick answer is lost
        let mut responses = request.receive_signal("Response")?;
        call(&self.shortcuts()?, &token)?;
        let response = responses.next().context("the portal went away")?;
        let (code, results): (u32, Vardict) = response.body().deserialize()?;
        match code {
            0 => Ok(results),
            1 => bail!("you cancelled the dialog"),
            _ => bail!("the desktop's portal refused"),
        }
    }

    /// A new session, in place of the old one.
    fn new_session(&self) -> Result<OwnedObjectPath> {
        if let Some(old) = lock(&self.session).take() {
            let session = Proxy::new(&self.connection, PORTAL, old, "org.freedesktop.portal.Session")?;
            let _ = session.call_method("Close", &());
        }
        let results = self.request(|portal, token| {
            let session = self.token();
            let options = HashMap::from([
                ("handle_token", Value::from(token)),
                ("session_handle_token", Value::from(session.as_str())),
            ]);
            portal.call("CreateSession", &(options,))
        })?;
        // the portal sends the path as a string
        let handle = results.get("session_handle").context("no session")?;
        let session = OwnedObjectPath::try_from(<&str>::try_from(handle)?.to_owned())?;
        *lock(&self.session) = Some(session.clone());
        Ok(session)
    }

    fn set_trigger(&self, new: Option<String>) {
        let changed = {
            let mut trigger = lock(&self.trigger);
            let changed = *trigger != new;
            *trigger = new;
            changed
        };
        if changed && let Some(notify) = self.changed.get() {
            notify();
        }
    }

    fn restore(&self) -> Result<()> {
        let session = self.new_session()?;
        let results = self.request(|portal, token| {
            let options = HashMap::from([("handle_token", Value::from(token))]);
            portal.call("ListShortcuts", &(&session, options))
        })?;
        self.set_trigger(trigger(&shortcuts_of(&results)));
        Ok(())
    }

    fn configure(&self) -> Result<()> {
        let Some(session) = lock(&self.session).clone() else { bail!("no session") };
        let options = HashMap::<&str, Value>::new();
        self.shortcuts()?.call_method("ConfigureShortcuts", &(&session, "", options))?;
        Ok(())
    }

    fn confirm(&self) -> Result<()> {
        // bound already: the desktop's settings change it
        if lock(&self.trigger).is_some() && self.version >= 2 {
            return self.configure();
        }
        let session = self.new_session()?;
        let suggestion = lock(&self.suggestion).map(|h| h.portal_trigger());
        let results = self.request(|portal, token| {
            let mut shortcut = HashMap::from([("description", Value::from("Set a Marker"))]);
            if let Some(suggestion) = &suggestion {
                shortcut.insert("preferred_trigger", Value::from(suggestion.as_str()));
            }
            let options = HashMap::from([("handle_token", Value::from(token))]);
            portal.call("BindShortcuts", &(&session, vec![(SHORTCUT, shortcut)], "", options))
        })?;
        let bound = trigger(&shortcuts_of(&results));
        let none = bound.is_none();
        self.set_trigger(bound);
        // a desktop that remembers an unbound shortcut shows no dialog again
        if none && self.version >= 2 {
            self.configure()?;
        }
        Ok(())
    }

    fn signal(&self, signal: &zbus::Message) {
        let header = signal.header();
        match header.member().map(|m| m.as_str()) {
            Some("Activated") => {
                if signal_id(signal).as_deref() == Some(SHORTCUT) {
                    let mut held = lock(&self.held);
                    if held.is_none_or(|since| since.elapsed() > HELD_AT_MOST) {
                        *held = Some(Instant::now());
                        self.hub.marker();
                    }
                }
            }
            Some("Deactivated") if signal_id(signal).as_deref() == Some(SHORTCUT) => *lock(&self.held) = None,
            Some("ShortcutsChanged") => {
                let body = signal.body();
                if let Ok((_, shortcuts)) = body.deserialize::<(OwnedObjectPath, Shortcuts)>() {
                    self.set_trigger(trigger(&shortcuts));
                }
            }
            _ => {}
        }
    }
}

/// The shortcut an `Activated` or `Deactivated` signal is about.
fn signal_id(signal: &zbus::Message) -> Option<String> {
    let body = signal.body();
    let (_, id, _, _): (OwnedObjectPath, String, u64, Vardict) = body.deserialize().ok()?;
    Some(id)
}

impl Binder for Binding {
    fn kind(&self) -> Kind {
        Kind::Portal
    }

    fn bind(&self, hotkey: Option<Hotkey>) -> Result<(), String> {
        *lock(&self.0.suggestion) = hotkey;
        Ok(())
    }

    fn bound(&self) -> Option<String> {
        lock(&self.0.trigger).clone()
    }

    fn restore(&self) {
        if let Err(e) = self.0.restore() {
            log::warn!("can't take up the Marker hotkey again: {e:#}");
        }
    }

    fn confirm(&self) -> Result<(), String> {
        self.0.confirm().map_err(|e| {
            log::warn!("the Marker hotkey wasn't confirmed: {e:#}");
            format!("{e:#}")
        })
    }

    fn watch(&self, changed: Changed) {
        let _ = self.0.changed.set(changed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_file_follows_a_program_that_moved() {
        let data = tempfile::tempdir().unwrap();
        let file = data.path().join("applications/de.nicojeske.nightcap.desktop");
        assert!(write_desktop_file(data.path(), Path::new("/a/Nightcap.AppImage")).unwrap());
        assert!(!write_desktop_file(data.path(), Path::new("/a/Nightcap.AppImage")).unwrap());
        assert!(write_desktop_file(data.path(), Path::new("/b/Nightcap.AppImage")).unwrap());
        let text = std::fs::read_to_string(file).unwrap();
        assert!(text.contains("Exec=\"/b/Nightcap.AppImage\""));
        // the window's and the notifications' icon
        let icon = text.lines().find_map(|line| line.strip_prefix("Icon=")).expect("an icon");
        assert!(std::fs::read(icon).unwrap().starts_with(b"\x89PNG"), "{icon}");
    }
}
