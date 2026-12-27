//! The Marker hotkey as a setting and as something bound: copied from Steam's `MarkerKey` at first setup,
//! bound through the platform (`RegisterHotKey`, the GlobalShortcuts portal), and warned about while unset.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use serde::Serialize;

use crate::hotkey::Hotkey;
use crate::hub::Hub;
use crate::settings;
use crate::steam::user;
use crate::warnings::{Section, Warning};

/// The id of the "Marker hotkey not set" warning.
pub const UNSET: &str = "marker-hotkey";

/// How this PC binds a hotkey.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `RegisterHotKey`.
    Windows,
    /// The GlobalShortcuts portal.
    Portal,
    /// Neither: the desktop's own shortcut runs `nightcap marker`.
    Command,
}

pub trait Binder: Send + Sync {
    fn kind(&self) -> Kind;

    /// Binds `hotkey` in place of what was bound. A portal only takes it as the suggestion its dialog
    /// will show.
    fn bind(&self, hotkey: Option<Hotkey>) -> Result<(), String>;

    /// What is bound now, in words.
    fn bound(&self) -> Option<String>;

    /// Portal: takes up the binding confirmed earlier, without a dialog.
    fn restore(&self) {}

    /// Portal: the desktop's dialog, to confirm or change the binding.
    fn confirm(&self) -> Result<(), String> {
        Err("this PC has no shortcut dialog".into())
    }

    /// Calls `changed` whenever what is bound changes by itself.
    fn watch(&self, _changed: Box<dyn Fn() + Send + Sync>) {}
}

/// No way to bind a key: the desktop's own shortcuts run `nightcap marker`.
pub struct Command;

impl Binder for Command {
    fn kind(&self) -> Kind {
        Kind::Command
    }

    fn bind(&self, _hotkey: Option<Hotkey>) -> Result<(), String> {
        Ok(())
    }

    fn bound(&self) -> Option<String> {
        None
    }
}

/// What the window shows.
#[derive(Serialize, Debug)]
pub struct State {
    pub kind: Kind,
    /// Nightcap's setting: on a portal the suggested trigger.
    pub hotkey: Option<String>,
    /// What is bound, in words. None: not set.
    pub active: Option<String>,
    /// `hotkey` was copied from Steam.
    pub from_steam: bool,
    pub sound: bool,
    /// The command a desktop shortcut can run.
    pub command: String,
    /// That command has come in (a desktop that binds it itself).
    pub command_seen: bool,
}

pub struct Hotkeys {
    settings: PathBuf,
    hub: Arc<Hub>,
    binder: Box<dyn Binder>,
    command: String,
}

impl Hotkeys {
    pub fn new(settings: PathBuf, hub: Arc<Hub>, binder: Box<dyn Binder>, command: String) -> Arc<Hotkeys> {
        Arc::new(Hotkeys { settings, hub, binder, command })
    }

    fn load(&self) -> settings::MarkerSettings {
        settings::load_marker(&self.settings).unwrap_or_else(|e| {
            log::warn!("{e:#}");
            settings::MarkerSettings {
                hotkey: None,
                sound: true,
                confirmed: false,
                from_steam: false,
                command_seen: false,
            }
        })
    }

    /// Binds what is set, taking Steam's key first if nothing was ever set up.
    pub fn start(self: &Arc<Self>, steam: Option<&Path>) {
        let weak: Weak<Hotkeys> = Arc::downgrade(self);
        self.binder.watch(Box::new(move || {
            if let Some(hotkeys) = weak.upgrade() {
                // the desktop changed the binding
                let confirmed = hotkeys.binder.bound().is_some();
                hotkeys.save(settings::save_marker_confirmed(&hotkeys.settings, confirmed));
                hotkeys.look();
            }
        }));
        let saved = self.load();
        match saved.hotkey {
            Some(name) => {
                let hotkey = name.as_deref().and_then(|n| n.parse().ok());
                if let Err(e) = self.binder.bind(hotkey) {
                    log::warn!("can't bind the Marker hotkey {}: {e}", name.unwrap_or_default());
                }
                if saved.confirmed {
                    self.binder.restore();
                }
            }
            None => self.copy_from_steam(steam),
        }
        self.look();
    }

    fn copy_from_steam(&self, steam: Option<&Path>) {
        // without a localconfig.vdf to read, the next start tries again
        let Some(value) = steam.and_then(user::marker_key) else { return };
        let mut hotkey =
            Hotkey::from_steam(&value).filter(|h| self.binder.kind() != Kind::Windows || h.windows().is_some());
        if let Err(e) = self.binder.bind(hotkey) {
            log::warn!("Steam's Marker key {value} can't be taken: {e}");
            hotkey = None;
        }
        let name = hotkey.map(|h| h.to_string());
        log::info!("Steam's Marker key is {value}: the Marker hotkey is {}", name.as_deref().unwrap_or("not set"));
        self.save(settings::save_marker_hotkey(&self.settings, name.as_deref(), name.is_some()));
    }

    fn save(&self, result: anyhow::Result<()>) {
        if let Err(e) = result {
            log::error!("can't save the settings: {e:#}");
        }
    }

    /// The window's choice. A key that can't be bound leaves the old one.
    pub fn set(&self, hotkey: Option<Hotkey>) -> Result<(), String> {
        if let Err(e) = self.binder.bind(hotkey) {
            let old = self.load().hotkey.flatten().and_then(|n| n.parse().ok());
            if let Err(e) = self.binder.bind(old) {
                log::warn!("can't bind the old Marker hotkey again: {e}");
            }
            self.look();
            return Err(e);
        }
        let name = hotkey.map(|h| h.to_string());
        self.save(settings::save_marker_hotkey(&self.settings, name.as_deref(), false));
        self.look();
        Ok(())
    }

    /// "Confirm with KDE": waits for the user's answer.
    pub fn confirm(&self) -> Result<(), String> {
        let result = self.binder.confirm();
        let confirmed = self.binder.bound().is_some();
        self.save(settings::save_marker_confirmed(&self.settings, confirmed));
        self.look();
        result
    }

    /// `nightcap marker` came in: on a desktop that binds it itself, its shortcut is set up.
    pub fn command_received(&self) {
        if self.binder.kind() == Kind::Command && !self.load().command_seen {
            self.save(settings::save_marker_command_seen(&self.settings));
            self.look();
        }
    }

    pub fn sound(&self) -> bool {
        self.load().sound
    }

    pub fn set_sound(&self, sound: bool) {
        self.save(settings::save_marker_sound(&self.settings, sound));
    }

    pub fn state(&self) -> State {
        let saved = self.load();
        let hotkey = saved.hotkey.flatten();
        let kind = self.binder.kind();
        let active = self.binder.bound();
        // a portal's binding is the desktop's: its dialog may have been given another key than Steam's
        let bound_to_it = match (kind, &active, hotkey.as_deref().and_then(|n| n.parse::<Hotkey>().ok())) {
            (Kind::Portal, Some(words), Some(hotkey)) => hotkey.described_as(words),
            _ => true,
        };
        State {
            kind,
            from_steam: saved.from_steam && hotkey.is_some() && bound_to_it,
            hotkey,
            active,
            sound: saved.sound,
            command: self.command.clone(),
            command_seen: saved.command_seen,
        }
    }

    /// Raises or clears "Marker hotkey not set", and tells the window.
    fn look(&self) {
        let kind = self.binder.kind();
        // a desktop's own shortcut can't be seen from here, only that the command has come in
        let set = match kind {
            Kind::Command => self.load().command_seen,
            Kind::Portal | Kind::Windows => self.binder.bound().is_some(),
        };
        if set {
            self.hub.clear(UNSET);
        } else {
            let body = match kind {
                Kind::Command => format!(
                    "This desktop can't give Nightcap a hotkey. Add a shortcut in its settings that runs {}; this \
                     goes once Nightcap has received it.",
                    self.command
                ),
                Kind::Portal => format!(
                    "No key sets a Marker yet. Confirm one with your desktop under Marker hotkey, or run {}.",
                    self.command
                ),
                Kind::Windows => {
                    format!("No key sets a Marker yet. Set one under Marker hotkey, or run {}.", self.command)
                }
            };
            let mut warning = Warning::new(UNSET, Section::Marker, "Marker hotkey not set", body).quiet();
            warning = warning.leads_to("Marker hotkey", Section::Marker);
            self.hub.raise(warning);
        }
        self.hub.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        kind: Option<Kind>,
        /// Another program has these.
        taken: Vec<&'static str>,
        /// What the desktop's dialog ended up binding, whatever was asked for.
        chosen: Option<&'static str>,
        bound: Mutex<Option<String>>,
    }

    impl Binder for Fake {
        fn kind(&self) -> Kind {
            self.kind.unwrap_or(Kind::Windows)
        }

        fn bind(&self, hotkey: Option<Hotkey>) -> Result<(), String> {
            let name = hotkey.map(|h| h.to_string());
            if name.as_deref().is_some_and(|n| self.taken.contains(&n)) {
                *self.bound.lock().unwrap() = None;
                return Err("already registered".into());
            }
            *self.bound.lock().unwrap() = self.chosen.map(Into::into).or(name);
            Ok(())
        }

        fn bound(&self) -> Option<String> {
            self.bound.lock().unwrap().clone()
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        hub: Arc<Hub>,
    }

    impl Setup {
        fn new(steam_key: Option<&str>) -> Setup {
            let dir = tempfile::tempdir().unwrap();
            if let Some(key) = steam_key {
                let config = dir.path().join("userdata/1/config");
                std::fs::create_dir_all(&config).unwrap();
                let vdf =
                    format!("\"UserLocalConfigStore\"\n{{\n\"GameRecording\"\n{{\n\"MarkerKey\" \"{key}\"\n}}\n}}\n");
                std::fs::write(config.join("localconfig.vdf"), vdf).unwrap();
            }
            Setup { dir, hub: Arc::new(Hub::default()) }
        }

        fn start(&self, fake: Fake) -> Arc<Hotkeys> {
            let settings = self.dir.path().join("settings.json");
            let hotkeys = Hotkeys::new(settings, self.hub.clone(), Box::new(fake), "nightcap marker".into());
            hotkeys.start(Some(self.dir.path()));
            hotkeys
        }

        fn body(&self) -> String {
            self.hub.status().warnings.into_iter().find(|w| w.id == UNSET).map(|w| w.body).unwrap_or_default()
        }

        fn warned(&self) -> bool {
            self.hub.status().warnings.iter().any(|w| w.id == UNSET && w.quiet)
        }
    }

    #[test]
    fn steams_key_is_copied_at_first_setup_only() {
        let setup = Setup::new(Some("KEY_PAD_MINUS"));
        let hotkeys = setup.start(Fake::default());
        assert_eq!(hotkeys.state().hotkey.as_deref(), Some("PAD_MINUS"));
        assert!(hotkeys.state().active.is_some() && !setup.warned());
        assert!(hotkeys.state().from_steam);
        // from then on it is Nightcap's own
        hotkeys.set(Some("Ctrl+F9".parse().unwrap())).unwrap();
        let again = setup.start(Fake::default());
        assert_eq!(again.state().hotkey.as_deref(), Some("Ctrl+F9"));
        assert!(!again.state().from_steam, "the user's own choice");
    }

    #[test]
    fn a_key_the_user_picked_in_the_desktops_dialog_isnt_steams() {
        let setup = Setup::new(Some("KEY_F9"));
        // the dialog was offered F9, and the user chose F8
        let hotkeys = setup.start(Fake { kind: Some(Kind::Portal), chosen: Some("F8"), ..Fake::default() });
        assert!(!hotkeys.state().from_steam);
        let setup = Setup::new(Some("Ctrl\tKEY_F9"));
        let hotkeys = setup.start(Fake { kind: Some(Kind::Portal), chosen: Some("Strg+F9"), ..Fake::default() });
        assert!(hotkeys.state().from_steam, "the desktop's own words for Steam's key");
    }

    #[test]
    fn a_key_that_cant_be_copied_leaves_none_set() {
        for (steam, fake) in [
            (Some("KEY_NONE"), Fake::default()),
            (Some("KEY_WHEEL_UP"), Fake::default()),
            (Some("KEY_PAD_ENTER"), Fake::default()),
            (Some("KEY_F12"), Fake { taken: vec!["F12"], ..Fake::default() }),
            (None, Fake::default()),
        ] {
            let setup = Setup::new(steam);
            let hotkeys = setup.start(fake);
            assert_eq!(hotkeys.state().hotkey, None, "{steam:?}");
            assert!(setup.warned(), "{steam:?}");
        }
    }

    #[test]
    fn clearing_warns_and_setting_again_clears_the_warning() {
        let setup = Setup::new(Some("KEY_F9"));
        let hotkeys = setup.start(Fake::default());
        hotkeys.set(None).unwrap();
        assert!(setup.warned());
        hotkeys.set(Some("F8".parse().unwrap())).unwrap();
        assert!(!setup.warned());
    }

    #[test]
    fn a_key_another_program_has_isnt_taken_over() {
        let setup = Setup::new(Some("KEY_F9"));
        let hotkeys = setup.start(Fake { taken: vec!["F8"], ..Fake::default() });
        assert!(hotkeys.set(Some("F8".parse().unwrap())).is_err());
        assert_eq!(hotkeys.state().hotkey.as_deref(), Some("F9"));
        assert_eq!(hotkeys.state().active.as_deref(), Some("F9"));
    }

    #[test]
    fn without_a_portal_the_hotkey_is_not_set_until_the_command_has_come_in() {
        let setup = Setup::new(Some("KEY_F9"));
        let command = || Fake { kind: Some(Kind::Command), ..Fake::default() };
        let hotkeys = setup.start(command());
        assert!(setup.warned());
        assert!(setup.body().contains("nightcap marker"));
        hotkeys.command_received();
        assert!(!setup.warned());
        // the desktop's shortcut stays when Nightcap starts again
        setup.hub.clear(UNSET);
        setup.start(command());
        assert!(!setup.warned());
    }
}
