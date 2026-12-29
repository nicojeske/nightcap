//! The settings the window changes, in the settings file (`settings.json` in Nightcap's config folder).
//! Keys (all optional):
//!
//! - `root`: the folder Recordings go into (the file's other reader is `config`).
//! - `root_move_from`: the root before the last change, while its footage is moved.
//! - `buffer_hours`, `buffer_gb`: the Buffer's limits. Absent: 6 hours and 64 GB.
//! - `steam_root`: the Steam installation.
//! - `voice_apps`: names of the voice-chat programs, for the Voice Track. Absent: Discord, TeamSpeak,
//!   Mumble.
//! - `skipped_games`: appids of the Skipped games. Followed at once: the running main process reads it all
//!   the time.
//! - `marker_hotkey`: the Marker hotkey (`Ctrl+F11`, `PAD_MINUS`), or null for none. Absent: not set up yet.
//! - `marker_sound`: whether a Marker makes a sound. Absent: true.
//! - `marker_confirmed`: Linux: the hotkey was confirmed in the desktop's portal dialog.
//! - `marker_from_steam`: the hotkey is the one copied from Steam at first setup.
//! - `marker_command_seen`: `nightcap marker` has come in on a desktop that binds it itself.
//! - `checklist_done`: the first-run checklist was closed with Done. Absent: it is shown.
//! - `mic`: the microphone for the Mic Track, as the sound system names the device (PipeWire's
//!   `node.name`; on Windows the endpoint's id, or its name). Absent or null: the system's default.
//! - `clean_mic`: whether the Mic track is cleaned (noise down, level evened out, ADR 0005). Absent: true;
//!   false: the mic as delivered. Only its switch in the window writes it.
//!
//! - `beta_updates`: the Beta updates switch. Absent: false.
//! - `update_notified`: the newest version a notification was shown for.
//! - `autostart`: Start with the system. Absent: true.
//! - `quality`: `low`, `standard` (absent) or `high`.
//! - `codec`: `hevc` (absent) or `av1`.
//!
//! A Recording reads the file when it starts, so a change applies from the next one.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value};

use crate::config::{AudioSettings, BufferPrefs, VideoPrefs, read_or_empty};
use crate::recording::writer::write_atomically;

/// The video settings in the file at `path` (the defaults without one).
pub fn load_video(path: &Path) -> Result<VideoPrefs> {
    VideoPrefs::new(&read_or_empty(path)?).with_context(|| format!("reading {}", path.display()))
}

/// Puts `video` into the file at `path`, keeping its other settings.
pub fn save_video(path: &Path, video: &VideoPrefs) -> Result<()> {
    change(path, |settings| {
        settings.insert("quality".into(), serde_json::to_value(video.quality)?);
        settings.insert("codec".into(), serde_json::to_value(video.codec)?);
        Ok(())
    })
}

/// The Audio tracks settings in the file at `path` (the defaults without one), read as a Recording reads them.
pub fn load_audio(path: &Path) -> Result<AudioSettings> {
    AudioSettings::new(&read_or_empty(path)?).with_context(|| format!("reading {}", path.display()))
}

/// Whether the file at `path` says to clean the mic, read as a Recording reads it.
pub fn load_clean_mic(path: &Path) -> Result<bool> {
    crate::config::clean_mic(&read_or_empty(path)?).with_context(|| format!("reading {}", path.display()))
}

pub fn save_clean_mic(path: &Path, clean: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("clean_mic".into(), clean.into());
        Ok(())
    })
}

/// The Skipped games in the file at `path`.
pub fn load_skipped(path: &Path) -> Result<BTreeSet<u32>> {
    skipped_in(&read(path)?).with_context(|| format!("skipped_games in {}", path.display()))
}

/// Makes the Game `appid` a Skipped game, or records it again.
pub fn set_skipped(path: &Path, appid: u32, skipped: bool) -> Result<()> {
    change(path, |settings| {
        let mut games = skipped_in(settings).with_context(|| format!("skipped_games in {}", path.display()))?;
        if skipped {
            games.insert(appid);
        } else {
            games.remove(&appid);
        }
        settings.insert("skipped_games".into(), games.into_iter().collect::<Vec<_>>().into());
        Ok(())
    })
}

fn skipped_in(settings: &Map<String, Value>) -> serde_json::Result<BTreeSet<u32>> {
    settings.get("skipped_games").map_or_else(|| Ok(BTreeSet::new()), |listed| serde_json::from_value(listed.clone()))
}

/// Puts `audio` into the file at `path`, keeping its other settings.
pub fn save_audio(path: &Path, audio: &AudioSettings) -> Result<()> {
    change(path, |settings| {
        settings.insert("voice_apps".into(), audio.voice_apps.clone().into());
        match &audio.mic {
            Some(mic) => settings.insert("mic".into(), mic.clone().into()),
            None => settings.remove("mic"),
        };
        Ok(())
    })
}

/// The Buffer's limits in the file at `path` (the defaults without one).
pub fn load_buffer(path: &Path) -> Result<BufferPrefs> {
    BufferPrefs::new(|_| None, &read_or_empty(path)?).with_context(|| format!("reading {}", path.display()))
}

pub fn save_buffer(path: &Path, buffer: BufferPrefs) -> Result<()> {
    change(path, |settings| {
        settings.insert("buffer_hours".into(), buffer.hours.into());
        settings.insert("buffer_gb".into(), buffer.gb.into());
        Ok(())
    })
}

/// Puts the new `root` into the file at `path`, with the old one while its footage is still to be moved.
pub fn save_root(path: &Path, root: &Path, move_from: Option<&Path>) -> Result<()> {
    let text = |p: &Path| p.to_str().map(str::to_owned).with_context(|| format!("{} isn't text", p.display()));
    change(path, |settings| {
        settings.insert("root".into(), text(root)?.into());
        match move_from {
            Some(from) => settings.insert("root_move_from".into(), text(from)?.into()),
            None => settings.remove("root_move_from"),
        };
        Ok(())
    })
}

/// Whether Nightcap starts with the system (absent: yes).
pub fn load_autostart(path: &Path) -> Result<bool> {
    Ok(read(path)?.get("autostart").and_then(Value::as_bool).unwrap_or(true))
}

pub fn save_autostart(path: &Path, on: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("autostart".into(), on.into());
        Ok(())
    })
}

/// Whether the first-run checklist was closed with Done.
pub fn load_checklist_done(path: &Path) -> Result<bool> {
    Ok(read(path)?.get("checklist_done").and_then(Value::as_bool).unwrap_or(false))
}

pub fn save_checklist_done(path: &Path) -> Result<()> {
    change(path, |settings| {
        settings.insert("checklist_done".into(), true.into());
        Ok(())
    })
}

/// The Marker hotkey's settings.
#[derive(Debug, PartialEq)]
pub struct MarkerSettings {
    /// None: not set up yet. `Some(None)`: no hotkey.
    pub hotkey: Option<Option<String>>,
    pub sound: bool,
    pub confirmed: bool,
    /// The hotkey is the one copied from Steam at first setup.
    pub from_steam: bool,
    pub command_seen: bool,
}

pub fn load_marker(path: &Path) -> Result<MarkerSettings> {
    let settings = read(path)?;
    let flag = |key: &str, default| settings.get(key).and_then(Value::as_bool).unwrap_or(default);
    Ok(MarkerSettings {
        hotkey: settings.get("marker_hotkey").map(|v| v.as_str().map(str::to_owned)),
        sound: flag("marker_sound", true),
        confirmed: flag("marker_confirmed", false),
        from_steam: flag("marker_from_steam", false),
        command_seen: flag("marker_command_seen", false),
    })
}

pub fn save_marker_hotkey(path: &Path, hotkey: Option<&str>, from_steam: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("marker_hotkey".into(), hotkey.into());
        settings.insert("marker_from_steam".into(), from_steam.into());
        Ok(())
    })
}

pub fn save_marker_command_seen(path: &Path) -> Result<()> {
    change(path, |settings| {
        settings.insert("marker_command_seen".into(), true.into());
        Ok(())
    })
}

pub fn save_marker_sound(path: &Path, sound: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("marker_sound".into(), sound.into());
        Ok(())
    })
}

pub fn save_marker_confirmed(path: &Path, confirmed: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("marker_confirmed".into(), confirmed.into());
        Ok(())
    })
}

/// What the updater keeps.
#[derive(Debug, Default, PartialEq)]
pub struct UpdateSettings {
    pub beta: bool,
    pub notified: Option<String>,
}

pub fn load_updates(path: &Path) -> Result<UpdateSettings> {
    let settings = read(path)?;
    Ok(UpdateSettings {
        beta: settings.get("beta_updates").and_then(Value::as_bool).unwrap_or(false),
        notified: settings.get("update_notified").and_then(Value::as_str).map(str::to_owned),
    })
}

pub fn save_beta_updates(path: &Path, beta: bool) -> Result<()> {
    change(path, |settings| {
        settings.insert("beta_updates".into(), beta.into());
        Ok(())
    })
}

pub fn save_update_notified(path: &Path, version: &str) -> Result<()> {
    change(path, |settings| {
        settings.insert("update_notified".into(), version.into());
        Ok(())
    })
}

fn read(path: &Path) -> Result<Map<String, Value>> {
    let text = read_or_empty(path)?;
    serde_json::from_str(&text).with_context(|| format!("the settings file {}", path.display()))
}

/// Rewrites the file at `path` with what `edit` does to its settings.
fn change(path: &Path, edit: impl FnOnce(&mut Map<String, Value>) -> Result<()>) -> Result<()> {
    // the tray, the window and the command line change it each on their own thread
    static CHANGING: Mutex<()> = Mutex::new(());
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut settings = read(path)?;
    edit(&mut settings)?;
    let dir = path.parent().context("the settings file has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    write_atomically(path, format!("{}\n", serde_json::to_string_pretty(&settings)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_settings_keep_apart_no_hotkey_and_not_set_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let fresh = load_marker(&path).unwrap();
        assert_eq!(
            fresh,
            MarkerSettings { hotkey: None, sound: true, confirmed: false, from_steam: false, command_seen: false }
        );
        std::fs::write(&path, r#"{"root": "/r"}"#).unwrap();
        save_marker_hotkey(&path, None, false).unwrap();
        assert_eq!(load_marker(&path).unwrap().hotkey, Some(None));
        save_marker_hotkey(&path, Some("F9"), true).unwrap();
        save_marker_sound(&path, false).unwrap();
        save_marker_confirmed(&path, true).unwrap();
        let saved = load_marker(&path).unwrap();
        assert_eq!(
            saved,
            MarkerSettings {
                hotkey: Some(Some("F9".into())),
                sound: false,
                confirmed: true,
                from_steam: true,
                command_seen: false
            }
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"root\""));
    }

    #[test]
    fn starting_with_the_system_is_on_until_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(load_autostart(&path).unwrap());
        save_autostart(&path, false).unwrap();
        assert!(!load_autostart(&path).unwrap());
    }

    #[test]
    fn the_checklist_stays_gone_once_done() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(!load_checklist_done(&path).unwrap());
        save_checklist_done(&path).unwrap();
        save_audio(&path, &AudioSettings { voice_apps: vec![], mic: None }).unwrap();
        assert!(load_checklist_done(&path).unwrap());
    }

    #[test]
    fn without_a_file_the_defaults_apply() {
        let dir = tempfile::tempdir().unwrap();
        let audio = load_audio(&dir.path().join("settings.json")).unwrap();
        assert_eq!(audio.voice_apps, ["Discord", "TeamSpeak", "Mumble"]);
        assert_eq!(audio.mic, None);
    }

    #[test]
    fn a_change_is_read_back_and_other_settings_stay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"root": "/mnt/big", "later": {"a": 1}}"#).unwrap();
        let audio =
            AudioSettings { voice_apps: vec!["Discord".into(), "vesktop".into()], mic: Some("alsa_input.usb".into()) };
        save_audio(&path, &audio).unwrap();
        assert_eq!(load_audio(&path).unwrap(), audio);
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((&file["root"], &file["later"]["a"]), (&"/mnt/big".into(), &1.into()));
    }

    #[test]
    fn the_mic_cleaning_is_on_until_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(load_clean_mic(&path).unwrap());
        save_clean_mic(&path, false).unwrap();
        assert!(!load_clean_mic(&path).unwrap());
        save_clean_mic(&path, true).unwrap();
        assert!(load_clean_mic(&path).unwrap());
    }

    #[test]
    fn saving_the_audio_settings_leaves_the_mic_cleaning_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let change_mic_and_voice_apps = || {
            save_audio(&path, &AudioSettings { voice_apps: vec!["vesktop".into()], mic: Some("m".into()) }).unwrap();
            save_audio(&path, &AudioSettings { voice_apps: vec![], mic: None }).unwrap();
        };
        // never switched: the key stays out
        change_mic_and_voice_apps();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("clean_mic"));
        save_clean_mic(&path, false).unwrap();
        change_mic_and_voice_apps();
        assert!(!load_clean_mic(&path).unwrap());
    }

    #[test]
    fn no_voice_apps_stays_none_and_the_default_mic_leaves_the_key_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_audio(&path, &AudioSettings { voice_apps: vec![], mic: Some("m".into()) }).unwrap();
        save_audio(&path, &AudioSettings { voice_apps: vec![], mic: None }).unwrap();
        assert_eq!(load_audio(&path).unwrap(), AudioSettings { voice_apps: vec![], mic: None });
        assert!(!std::fs::read_to_string(&path).unwrap().contains("mic"));
    }

    #[test]
    fn games_are_skipped_and_recorded_again_keeping_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.json");
        assert!(load_skipped(&path).unwrap().is_empty());
        set_skipped(&path, 730, true).unwrap();
        save_audio(&path, &AudioSettings { voice_apps: vec!["a".into()], mic: None }).unwrap();
        set_skipped(&path, 3_000_000_000, true).unwrap();
        set_skipped(&path, 730, true).unwrap();
        assert_eq!(load_skipped(&path).unwrap(), BTreeSet::from([730, 3_000_000_000]));
        set_skipped(&path, 730, false).unwrap();
        assert_eq!(load_skipped(&path).unwrap(), BTreeSet::from([3_000_000_000]));
        assert_eq!(load_audio(&path).unwrap().voice_apps, ["a"]);
    }

    #[test]
    fn the_video_settings_are_read_back_beside_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_audio(&path, &AudioSettings { voice_apps: vec![], mic: None }).unwrap();
        let video = VideoPrefs { quality: crate::encode::Quality::High, codec: crate::encode::Codec::Av1 };
        save_video(&path, &video).unwrap();
        assert_eq!(load_video(&path).unwrap(), video);
        assert!(load_audio(&path).unwrap().voice_apps.is_empty());
    }

    #[test]
    fn writers_on_their_own_threads_keep_each_others_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::thread::scope(|threads| {
            threads.spawn(|| (0..50).for_each(|appid| set_skipped(&path, appid, true).unwrap()));
            threads.spawn(|| (0..50).for_each(|_| save_buffer(&path, BufferPrefs { hours: 2.0, gb: 3.0 }).unwrap()));
            threads
                .spawn(|| (0..50).for_each(|_| save_root(&path, Path::new("/new"), Some(Path::new("/old"))).unwrap()));
        });
        assert_eq!(load_skipped(&path).unwrap().len(), 50);
        assert_eq!(load_buffer(&path).unwrap(), BufferPrefs { hours: 2.0, gb: 3.0 });
        let file = read(&path).unwrap();
        assert_eq!((&file["root"], &file["root_move_from"]), (&"/new".into(), &"/old".into()));
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{oops").unwrap();
        assert!(save_audio(&path, &AudioSettings { voice_apps: vec![], mic: None }).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{oops");
    }
}
