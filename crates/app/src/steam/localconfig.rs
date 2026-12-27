//! Steam's `userdata/<account>/config/localconfig.vdf`: its Game Recording settings and what it keeps per
//! game. Nightcap only reads it, never writes it.
//!
//! `BackgroundRecordMode` is what Steam's own settings page calls the recording mode: 0 never, 1 always (in
//! the background), 2 manually (only on the hotkey). `PerGameSettings` excludes single games while the mode
//! is 1; Steam ignores it in the other modes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use keyvalues_parser::{Obj, Value};

use super::launch::normalize_appid;

/// `BackgroundRecordMode`: Steam records in the background.
const ALWAYS: &str = "1";

/// What Nightcap reads of one account's `localconfig.vdf`.
#[derive(Debug, Default, PartialEq)]
pub struct LocalConfig {
    /// `BackgroundRecordMode`; None: never set, which is off.
    pub record_mode: Option<String>,
    /// `PerGameSettings`: whether Steam records each game listed there.
    pub per_game: HashMap<u32, bool>,
    pub apps: HashMap<u32, App>,
}

/// What an account keeps about one game.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct App {
    pub launch_options: String,
    /// Unix seconds; 0: never.
    pub last_played: u64,
}

impl LocalConfig {
    /// Whether this account has Steam recording on: it records in the background, every game but the ones
    /// `PerGameSettings` excludes.
    pub fn records_in_background(&self) -> bool {
        self.record_mode.as_deref() == Some(ALWAYS)
    }
}

/// None if `text` isn't a readable `localconfig.vdf` (Steam may be rewriting it).
pub fn parse(text: &str) -> Option<LocalConfig> {
    let vdf = keyvalues_parser::parse(text).ok()?;
    let root = vdf.value.get_obj()?;
    let mut config = LocalConfig::default();
    if let Some(recording) = child(root, "GameRecording") {
        config.record_mode = string(recording, "BackgroundRecordMode").map(String::from);
        for (appid, settings) in objects(child(recording, "PerGameSettings")) {
            if let Some(enabled) = string(settings, "enabled") {
                config.per_game.insert(appid, enabled != "0");
            }
        }
    }
    let apps = ["Software", "Valve", "Steam", "apps"].iter().try_fold(root, |at, key| child(at, key));
    for (appid, app) in objects(apps) {
        let launch_options = string(app, "LaunchOptions").unwrap_or_default().to_owned();
        let last_played = string(app, "LastPlayed").and_then(|t| t.parse().ok()).unwrap_or(0);
        config.apps.insert(appid, App { launch_options, last_played });
    }
    Some(config)
}

/// Every account's `localconfig.vdf` in the Steam installation at `steam`, whether it is there or not.
pub fn files(steam: &Path) -> Vec<PathBuf> {
    let Ok(accounts) = std::fs::read_dir(steam.join("userdata")) else { return vec![] };
    accounts.filter_map(|a| Some(a.ok()?.path().join("config/localconfig.vdf"))).collect()
}

/// Whether launch options keep Nightcap's layer out of a game: `NIGHTCAP_DISABLE` set before `%command%`.
/// Without `%command%` Steam hands the options to the game as arguments, so it wouldn't be set.
pub fn disables_nightcap(launch_options: &str) -> bool {
    let Some((before, _)) = launch_options.split_once("%command%") else { return false };
    before.split_whitespace().any(|word| {
        word.strip_prefix("NIGHTCAP_DISABLE=").is_some_and(|value| !value.trim_matches(['"', '\'']).is_empty())
    })
}

/// Steam's own files differ in the case of keys.
fn get<'a>(obj: &'a Obj<'a>, key: &str) -> Option<&'a Value<'a>> {
    obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1.first()
}

fn child<'a>(obj: &'a Obj<'a>, key: &str) -> Option<&'a Obj<'a>> {
    get(obj, key)?.get_obj()
}

fn string<'a>(obj: &'a Obj<'a>, key: &str) -> Option<&'a str> {
    get(obj, key)?.get_str()
}

/// The objects under `obj` whose keys are appids (shortcuts' come signed).
fn objects<'a>(obj: Option<&'a Obj<'a>>) -> impl Iterator<Item = (u32, &'a Obj<'a>)> {
    obj.into_iter()
        .flat_map(|o| o.iter())
        .filter_map(|(key, values)| Some((normalize_appid(key.parse().ok()?), values.first()?.get_obj()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Steam writes it, cut down to what is read and a little around it.
    fn localconfig(mode: &str) -> String {
        format!(
            r#""UserLocalConfigStore"
{{
	"friends"
	{{
		"PersonaName"		"a \"quoted\" name"
	}}
	"Software"
	{{
		"Valve"
		{{
			"Steam"
			{{
				"apps"
				{{
					"730"
					{{
						"LastPlayed"		"1798300000"
						"LaunchOptions"		"-novid NIGHTCAP_DISABLE=1"
					}}
					"620"
					{{
						"LaunchOptions"		"NIGHTCAP_DISABLE=1 %command% -novid"
					}}
					"-1975771390"
					{{
						"lastplayed"		"1798200000"
					}}
				}}
			}}
		}}
	}}
	"GameRecording"
	{{
		"BackgroundRecordMode"		"{mode}"
		"InstantClipKey"		"Ctrl	KEY_F11"
		"PerGameSettings"
		{{
			"4150720"
			{{
				"enabled"		"0"
				"minutes"		"120"
			}}
			"620"
			{{
				"enabled"		"1"
			}}
		}}
	}}
}}
"#
        )
    }

    #[test]
    fn only_the_always_mode_is_steam_recording_on() {
        let on = |mode| parse(&localconfig(mode)).unwrap().records_in_background();
        assert!(on("1"));
        assert!(!on("0"), "never");
        assert!(!on("2"), "manual");
        assert!(!parse("\"UserLocalConfigStore\"\n{\n}\n").unwrap().records_in_background(), "never set up");
    }

    #[test]
    fn the_per_game_settings_say_which_games_steam_leaves_out() {
        let config = parse(&localconfig("1")).unwrap();
        assert_eq!(config.per_game, HashMap::from([(4150720, false), (620, true)]));
    }

    #[test]
    fn each_game_has_its_launch_options_and_when_it_was_played() {
        let config = parse(&localconfig("1")).unwrap();
        assert_eq!(config.apps[&730].last_played, 1_798_300_000);
        assert_eq!(config.apps[&620].launch_options, "NIGHTCAP_DISABLE=1 %command% -novid");
        // a shortcut's key is its appid as a signed number
        assert_eq!(config.apps[&(-1_975_771_390_i32 as u32)].last_played, 1_798_200_000);
    }

    #[test]
    fn a_half_written_file_reads_as_nothing() {
        let text = localconfig("1");
        assert_eq!(parse(&text[..text.len() / 2]), None);
    }

    #[test]
    fn launch_options_disable_nightcap_only_as_an_environment_variable() {
        assert!(disables_nightcap("NIGHTCAP_DISABLE=1 %command%"));
        assert!(disables_nightcap("MANGOHUD=1 NIGHTCAP_DISABLE=\"1\" gamemoderun %command% -novid"));
        // behind %command%, or without it, it is just an argument of the game
        assert!(!disables_nightcap("%command% NIGHTCAP_DISABLE=1"));
        assert!(!disables_nightcap("NIGHTCAP_DISABLE=1"));
        assert!(!disables_nightcap("NIGHTCAP_DISABLE= %command%"));
        assert!(!disables_nightcap("-novid"));
        assert!(!disables_nightcap(""));
    }
}
