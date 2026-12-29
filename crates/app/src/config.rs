//! Where Nightcap's files are: the root it records into, the Steam it reads, the pointer file. Settings come
//! from the settings file; `NIGHTCAP_ROOT` and `NIGHTCAP_STEAM_ROOT` win over it.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::audio::DEFAULT_VOICE_APPS;
use crate::encode::{Codec, Quality};

#[derive(Deserialize, Default)]
struct Settings {
    root: Option<PathBuf>,
    /// The root before the last change, while its footage is moved.
    root_move_from: Option<PathBuf>,
    buffer_hours: Option<f64>,
    buffer_gb: Option<f64>,
    steam_root: Option<PathBuf>,
    voice_apps: Option<Vec<String>>,
    mic: Option<String>,
    // read leniently: a value this version doesn't know means the default, not a broken file
    quality: Option<serde_json::Value>,
    codec: Option<serde_json::Value>,
    clean_mic: Option<serde_json::Value>,
}

/// What the settings say about the Tracks (the keys are described in `settings`).
#[derive(Serialize, Clone, Debug, PartialEq, Deserialize)]
pub struct AudioSettings {
    /// The apps whose sound goes on the Voice Track.
    pub voice_apps: Vec<String>,
    /// The device recorded on the Mic Track: its `node.name` on Linux, its endpoint id or name on Windows;
    /// None: the system's default, followed when it changes.
    pub mic: Option<String>,
}

impl AudioSettings {
    /// From the settings file's text (`{}` if there is none).
    pub fn new(settings: &str) -> Result<AudioSettings> {
        let settings: Settings = serde_json::from_str(settings).context("the settings file")?;
        Ok(AudioSettings {
            voice_apps: settings.voice_apps.unwrap_or_else(|| DEFAULT_VOICE_APPS.map(String::from).to_vec()),
            mic: settings.mic.filter(|m| !m.is_empty()),
        })
    }

    /// From this user's settings file.
    pub fn load() -> Result<AudioSettings> {
        AudioSettings::new(&settings_text()?)
    }
}

/// Whether the settings file's text (`{}` if there is none) says to clean the mic (`clean_mic`).
pub fn clean_mic(settings: &str) -> Result<bool> {
    let settings: Settings = serde_json::from_str(settings).context("the settings file")?;
    Ok(settings.clean_mic.is_none_or(|v| v != false))
}

/// [`clean_mic`] of this user's settings file.
pub fn load_clean_mic() -> Result<bool> {
    clean_mic(&settings_text()?)
}

/// What the settings say about the video.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoPrefs {
    pub quality: Quality,
    pub codec: Codec,
}

impl VideoPrefs {
    /// From the settings file's text (`{}` if there is none).
    pub fn new(settings: &str) -> Result<VideoPrefs> {
        let settings: Settings = serde_json::from_str(settings).context("the settings file")?;
        Ok(VideoPrefs {
            quality: settings.quality.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
            codec: settings.codec.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
        })
    }

    /// From this user's settings file.
    pub fn load() -> Result<VideoPrefs> {
        VideoPrefs::new(&settings_text()?)
    }
}

/// The Buffer's limits: the length of the footage and its size. `NIGHTCAP_BUFFER_HOURS` and
/// `NIGHTCAP_BUFFER_GB` win over the settings.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct BufferPrefs {
    pub hours: f64,
    pub gb: f64,
}

impl Default for BufferPrefs {
    fn default() -> Self {
        BufferPrefs { hours: 6.0, gb: 64.0 }
    }
}

impl BufferPrefs {
    pub fn new(env: impl Fn(&str) -> Option<String>, settings: &str) -> Result<BufferPrefs> {
        let settings: Settings = serde_json::from_str(settings).context("the settings file")?;
        let var = |name: &str| env(name).and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0);
        let set = |v: Option<f64>| v.filter(|v| *v > 0.0);
        let default = BufferPrefs::default();
        Ok(BufferPrefs {
            hours: var("NIGHTCAP_BUFFER_HOURS").or(set(settings.buffer_hours)).unwrap_or(default.hours),
            gb: var("NIGHTCAP_BUFFER_GB").or(set(settings.buffer_gb)).unwrap_or(default.gb),
        })
    }

    /// From this process's environment and settings file.
    pub fn load() -> Result<BufferPrefs> {
        BufferPrefs::new(|k| std::env::var(k).ok(), &settings_text()?)
    }

    pub fn valid(&self) -> bool {
        self.hours.is_finite() && self.gb.is_finite() && self.hours > 0.0 && self.gb > 0.0
    }
}

/// Where Nightcap's files are.
#[derive(Debug)]
pub struct Paths {
    /// Recordings go into `video/` under here.
    pub root: PathBuf,
    /// The root when nothing sets one.
    pub default_root: PathBuf,
    /// The root before the last change, while its footage is moved.
    pub move_from: Option<PathBuf>,
    /// The Steam installation, if one is set or found.
    pub steam_root: Option<PathBuf>,
    /// The user's data folder (`$XDG_DATA_HOME`), where the Vulkan loader looks for layers.
    pub data_home: PathBuf,
    /// The user's config folder (`$XDG_CONFIG_HOME`), where the desktop looks for autostart entries.
    pub config_home: PathBuf,
    /// The file that says where the root is (docs/format.md).
    pub pointer: PathBuf,
    /// The settings file.
    pub settings: PathBuf,
}

impl Paths {
    /// From the environment `env` and the settings file's text (`{}` if there is none).
    pub fn new(env: impl Fn(&str) -> Option<String>, settings: &str) -> Result<Paths> {
        let settings: Settings = serde_json::from_str(settings).context("the settings file")?;
        let var = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let base = dirs(&var)?;
        let set_root = var("NIGHTCAP_ROOT");
        // the move belongs to the root in the settings, not to one the environment names
        let move_from = settings.root_move_from.filter(|_| set_root.is_none());
        let default_root = base.data.clone();
        let root = set_root.or(settings.root).unwrap_or(base.data);
        let steam_root = var("NIGHTCAP_STEAM_ROOT").or(settings.steam_root).or(base.steam);
        let pointer = base.config.join("root");
        let settings = base.config.join("settings.json");
        let config_home = base.config.parent().context("the config folder has no parent")?.to_path_buf();
        Ok(Paths {
            root,
            default_root,
            move_from,
            steam_root,
            data_home: base.data_home,
            config_home,
            pointer,
            settings,
        })
    }

    /// From this process's environment and settings file.
    pub fn load() -> Result<Paths> {
        #[allow(unused_mut)]
        let mut paths = Paths::new(|k| std::env::var(k).ok(), &settings_text()?)?;
        #[cfg(windows)]
        if paths.steam_root.is_none() {
            paths.steam_root = crate::windows::registry::steam_path();
        }
        Ok(paths)
    }
}

/// The settings file's text, `{}` if there is none.
fn settings_text() -> Result<String> {
    let config = dirs(&|k| std::env::var(k).ok().map(PathBuf::from))?.config;
    read_or_empty(&config.join("settings.json"))
}

pub(crate) fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("{}".into()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The platform's folders for Nightcap: its data (the default root), its config, and Steam's default place.
struct Dirs {
    data: PathBuf,
    data_home: PathBuf,
    config: PathBuf,
    steam: Option<PathBuf>,
}

#[cfg(unix)]
fn dirs(var: &impl Fn(&str) -> Option<PathBuf>) -> Result<Dirs> {
    let home = var("HOME").context("HOME isn't set")?;
    let data = var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
    let config = var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let steam = [".local/share/Steam", ".steam/steam"].iter().map(|p| home.join(p)).find(|p| p.is_dir());
    Ok(Dirs { data: data.join("nightcap"), data_home: data, config: config.join("nightcap"), steam })
}

#[cfg(windows)]
fn dirs(var: &impl Fn(&str) -> Option<PathBuf>) -> Result<Dirs> {
    let data_home = var("LOCALAPPDATA").context("LOCALAPPDATA isn't set")?;
    let data = data_home.join("Nightcap");
    let config = var("APPDATA").context("APPDATA isn't set")?.join("Nightcap");
    // Steam's place comes from the registry (Paths::load)
    Ok(Dirs { data, data_home, config, steam: None })
}

// the folders under test are the XDG ones
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn linux_defaults_follow_xdg() {
        let p = Paths::new(env(&[("HOME", "/home/a")]), "{}").unwrap();
        assert_eq!(p.root, PathBuf::from("/home/a/.local/share/nightcap"));
        assert_eq!(p.pointer, PathBuf::from("/home/a/.config/nightcap/root"));
        assert_eq!(p.settings, PathBuf::from("/home/a/.config/nightcap/settings.json"));
        let p =
            Paths::new(env(&[("HOME", "/home/a"), ("XDG_DATA_HOME", "/d"), ("XDG_CONFIG_HOME", "/c")]), "{}").unwrap();
        assert_eq!(p.root, PathBuf::from("/d/nightcap"));
        assert_eq!(p.pointer, PathBuf::from("/c/nightcap/root"));
        assert_eq!((p.data_home, p.config_home), (PathBuf::from("/d"), PathBuf::from("/c")));
    }

    #[test]
    fn the_setting_names_the_root_and_the_environment_wins() {
        let settings = r#"{"root": "/mnt/big", "steam_root": "/s"}"#;
        let p = Paths::new(env(&[("HOME", "/home/a")]), settings).unwrap();
        assert_eq!((p.root, p.steam_root), (PathBuf::from("/mnt/big"), Some(PathBuf::from("/s"))));
        let e = env(&[("HOME", "/home/a"), ("NIGHTCAP_ROOT", "/tmp/r"), ("NIGHTCAP_STEAM_ROOT", "/tmp/s")]);
        let p = Paths::new(e, settings).unwrap();
        assert_eq!((p.root, p.steam_root), (PathBuf::from("/tmp/r"), Some(PathBuf::from("/tmp/s"))));
    }

    #[test]
    fn the_buffers_limits_default_to_6_h_and_64_gb_and_the_environment_wins() {
        let none = env(&[]);
        assert_eq!(BufferPrefs::new(&none, "{}").unwrap(), BufferPrefs { hours: 6.0, gb: 64.0 });
        let settings = r#"{"buffer_hours": 2, "buffer_gb": 0}"#;
        assert_eq!(BufferPrefs::new(&none, settings).unwrap(), BufferPrefs { hours: 2.0, gb: 64.0 });
        let tiny = env(&[("NIGHTCAP_BUFFER_HOURS", "0.01"), ("NIGHTCAP_BUFFER_GB", "0.5")]);
        assert_eq!(BufferPrefs::new(&tiny, settings).unwrap(), BufferPrefs { hours: 0.01, gb: 0.5 });
    }

    #[test]
    fn a_root_from_the_environment_has_no_move_to_finish() {
        let settings = r#"{"root": "/new", "root_move_from": "/old"}"#;
        let p = Paths::new(env(&[("HOME", "/home/a")]), settings).unwrap();
        assert_eq!(p.move_from, Some(PathBuf::from("/old")));
        let p = Paths::new(env(&[("HOME", "/home/a"), ("NIGHTCAP_ROOT", "/e")]), settings).unwrap();
        assert_eq!((p.move_from, p.default_root), (None, PathBuf::from("/home/a/.local/share/nightcap")));
    }

    #[test]
    fn quality_and_codec_are_settings_and_unknown_values_mean_the_default() {
        assert_eq!(VideoPrefs::new("{}").unwrap(), VideoPrefs { quality: Quality::Standard, codec: Codec::Hevc });
        let v = VideoPrefs::new(r#"{"quality": "low", "codec": "av1"}"#).unwrap();
        assert_eq!(v, VideoPrefs { quality: Quality::Low, codec: Codec::Av1 });
        let v = VideoPrefs::new(r#"{"quality": "ultra", "codec": 7}"#).unwrap();
        assert_eq!(v, VideoPrefs::default());
    }

    #[test]
    fn the_voice_apps_and_the_mic_are_settings() {
        let a = AudioSettings::new("{}").unwrap();
        assert_eq!(a.voice_apps, ["Discord", "TeamSpeak", "Mumble"]);
        assert_eq!(a.mic, None);
        let a = AudioSettings::new(r#"{"voice_apps": ["Vesktop"], "mic": "alsa_input.usb-desk"}"#).unwrap();
        assert_eq!(a.voice_apps, ["Vesktop"]);
        assert_eq!(a.mic.as_deref(), Some("alsa_input.usb-desk"));
    }

    #[test]
    fn the_mic_is_cleaned_unless_the_file_says_false() {
        assert!(clean_mic("{}").unwrap());
        assert!(clean_mic(r#"{"clean_mic": true}"#).unwrap());
        assert!(!clean_mic(r#"{"clean_mic": false}"#).unwrap());
        // a value this version doesn't know means the default
        assert!(clean_mic(r#"{"clean_mic": "no"}"#).unwrap());
    }
}
