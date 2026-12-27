//! The Games the settings window lists: the recently played ones and every Skipped game, and the whole
//! library (installed games and shortcuts) by search.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::steam::localconfig::{self, disables_nightcap};
use crate::steam::names;

/// How many recently played Games are listed.
const RECENT: usize = 10;

/// One row of the Games list.
#[derive(Serialize, Debug, PartialEq)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    /// A non-Steam game the user added to Steam.
    pub shortcut: bool,
    /// The anti-cheat it is known to have.
    pub anti_cheat: Option<&'static str>,
    pub skipped: bool,
    /// Its launch options already keep Nightcap out of it.
    pub opted_out: bool,
}

/// A Game Steam knows of.
struct Known {
    name: String,
    shortcut: bool,
    /// A store game's folder.
    folder: Option<PathBuf>,
    last_played: u64,
    launch_options: String,
}

/// The list for the Games section. Without a `search`: the last `RECENT` Games played, newest first, then the
/// other Skipped games. With one: every Game whose name has it.
pub fn list(steam: Option<&Path>, skipped: &[u32], search: &str) -> Vec<Game> {
    let mut known = steam.map(library).unwrap_or_default();
    // a Skipped game stays listed after it was uninstalled: the list is where it is unskipped
    for &appid in skipped {
        known.entry(appid).or_insert_with(|| Known {
            name: format!("Game {appid}"),
            shortcut: false,
            folder: None,
            last_played: 0,
            launch_options: String::new(),
        });
    }
    let search = search.trim().to_lowercase();
    let mut games: Vec<(u32, Known)> = known.into_iter().collect();
    games.sort_by_cached_key(|(appid, g)| (g.name.to_lowercase(), *appid));
    if search.is_empty() {
        // stable: games not played stay in name order
        games.sort_by_key(|(_, g)| std::cmp::Reverse(g.last_played));
        let mut played = 0;
        games.retain(|(appid, g)| {
            let recent = g.last_played > 0 && played < RECENT;
            played += usize::from(recent);
            recent || skipped.contains(appid)
        });
    } else {
        games.retain(|(_, g)| g.name.to_lowercase().contains(&search));
    }
    games
        .into_iter()
        .map(|(appid, g)| Game {
            appid,
            shortcut: g.shortcut,
            anti_cheat: anti_cheat(appid, g.folder.as_deref()),
            skipped: skipped.contains(&appid),
            opted_out: disables_nightcap(&g.launch_options),
            name: g.name,
        })
        .collect()
}

/// The installed games and the shortcuts, with what the accounts keep about them.
fn library(steam: &Path) -> HashMap<u32, Known> {
    let mut apps: HashMap<u32, localconfig::App> = HashMap::new();
    for file in localconfig::files(steam) {
        let Some(config) = std::fs::read_to_string(file).ok().and_then(|text| localconfig::parse(&text)) else {
            continue;
        };
        for (appid, app) in config.apps {
            // of several accounts, the one that played the game last
            if apps.get(&appid).is_none_or(|a| a.last_played < app.last_played) {
                apps.insert(appid, app);
            }
        }
    }
    let mut out = HashMap::new();
    for game in names::installed(steam).into_iter().filter(|g| !is_tool(&g.name)) {
        let app = apps.get(&game.appid).cloned().unwrap_or_default();
        let known = Known {
            name: game.name,
            shortcut: false,
            folder: Some(game.folder),
            last_played: app.last_played,
            launch_options: app.launch_options,
        };
        out.insert(game.appid, known);
    }
    for shortcut in names::shortcuts(steam) {
        let played = apps.get(&shortcut.appid).map_or(0, |a| a.last_played);
        let known = Known {
            name: shortcut.name,
            shortcut: true,
            folder: None,
            last_played: shortcut.last_played.max(played),
            launch_options: shortcut.launch_options,
        };
        out.insert(shortcut.appid, known);
    }
    out
}

/// Steam installs its runtimes and compatibility tools like games.
fn is_tool(name: &str) -> bool {
    ["Proton ", "Steam Linux Runtime", "Steamworks Common", "Steamworks Shared"].iter().any(|p| name.starts_with(p))
}

/// Valve's own games with VAC (CS2, CS 1.6, Source, DoD:S, TF2, L4D2, Dota 2, Garry's Mod).
const VAC: [u32; 8] = [730, 10, 240, 300, 440, 550, 570, 4000];

/// The anti-cheat of a game: VAC by its appid, EAC and BattlEye by the folders they ship in (at the top of
/// the game's folder or one below). Only a hint: a game may have one this doesn't see.
fn anti_cheat(appid: u32, folder: Option<&Path>) -> Option<&'static str> {
    if VAC.contains(&appid) {
        return Some("VAC");
    }
    let folders = |dir: &Path| -> Vec<(String, PathBuf)> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok);
        let dirs = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
        dirs.map(|e| (e.file_name().to_string_lossy().to_lowercase(), e.path())).collect()
    };
    let top = folders(folder?);
    let below: Vec<_> = top.iter().flat_map(|(_, path)| folders(path)).collect();
    top.iter().chain(&below).find_map(|(name, _)| match name.as_str() {
        "easyanticheat" | "easyanticheat_eos" => Some("EAC"),
        "battleye" => Some("BattlEye"),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A Steam with `n` installed games `Game 01`… (appids 1…), each played later than the one before, and a
    /// Proton.
    fn steam(n: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("steamapps/common")).unwrap();
        fs::create_dir_all(dir.path().join("userdata/1/config")).unwrap();
        let mut apps = String::new();
        for id in 1..=n {
            install(dir.path(), id, &format!("Game {id:02}"), "");
            apps += &format!("\"{id}\"\n{{\n\"LastPlayed\" \"{}\"\n}}\n", 1000 + id);
        }
        install(dir.path(), 9000, "Proton 10.0", "");
        apps += "\"9000\"\n{\n\"LastPlayed\" \"5000\"\n}\n";
        let config = format!(
            "\"UserLocalConfigStore\"\n{{\n\"Software\"\n{{\n\"Valve\"\n{{\n\"Steam\"\n{{\n\"apps\"\n{{\n{apps}}}\n}}\n}}\n}}\n}}\n"
        );
        fs::write(dir.path().join("userdata/1/config/localconfig.vdf"), config).unwrap();
        dir
    }

    fn install(steam: &Path, id: u32, name: &str, subfolder: &str) {
        let acf = format!("\"AppState\"\n{{\n\"name\" \"{name}\"\n\"installdir\" \"g{id}\"\n}}\n");
        fs::write(steam.join(format!("steamapps/appmanifest_{id}.acf")), acf).unwrap();
        fs::create_dir_all(steam.join(format!("steamapps/common/g{id}")).join(subfolder)).unwrap();
    }

    fn names(games: &[Game]) -> Vec<&str> {
        games.iter().map(|g| g.name.as_str()).collect()
    }

    #[test]
    fn the_last_ten_games_played_newest_first() {
        let steam = steam(12);
        let games = list(Some(steam.path()), &[], "");
        let want: Vec<String> = (3..=12).rev().map(|i| format!("Game {i:02}")).collect();
        assert_eq!(names(&games), want);
        assert!(games.iter().all(|g| !g.skipped && !g.shortcut && !g.opted_out));
    }

    #[test]
    fn every_skipped_game_is_listed_too_installed_or_not() {
        let steam = steam(12);
        let games = list(Some(steam.path()), &[1, 12, 777], "");
        assert_eq!(games.len(), 12);
        assert_eq!(names(&games)[9..], ["Game 03", "Game 01", "Game 777"]);
        assert_eq!(games.iter().filter(|g| g.skipped).map(|g| g.appid).collect::<Vec<_>>(), [12, 1, 777]);
        assert_eq!(names(&list(None, &[777], "")), ["Game 777"]);
    }

    #[test]
    fn the_search_goes_through_the_whole_library() {
        let steam = steam(12);
        install(steam.path(), 50, "Never Played", "");
        let found = |search| names(&list(Some(steam.path()), &[], search)).join(", ");
        assert_eq!(found("never"), "Never Played");
        assert_eq!(found("GAME 0"), (1..=9).map(|i| format!("Game {i:02}")).collect::<Vec<_>>().join(", "));
        assert_eq!(found("proton"), "", "Steam's tools are no Games");
        assert!(!names(&list(Some(steam.path()), &[], "")).contains(&"Never Played"));
    }

    #[test]
    fn a_shortcut_is_listed_with_its_tag_and_launch_options() {
        let steam = steam(1);
        let mut vdf = b"\x00shortcuts\x00\x000\x00\x01AppName\x00Emu\x00\x01exe\x00\"/g/emu\"\x00".to_vec();
        vdf.extend(b"\x01LaunchOptions\x00NIGHTCAP_DISABLE=1 %command%\x00\x02LastPlayTime\x00");
        vdf.extend(9000_i32.to_le_bytes());
        vdf.extend(b"\x08\x08\x08");
        fs::write(steam.path().join("userdata/1/config/shortcuts.vdf"), vdf).unwrap();
        let games = list(Some(steam.path()), &[], "");
        assert_eq!(names(&games), ["Emu", "Game 01"]);
        assert!(games[0].shortcut && games[0].opted_out);
    }

    #[test]
    fn anti_cheat_is_tagged_where_it_shows() {
        let steam = steam(0);
        install(steam.path(), 730, "Counter-Strike 2", "");
        install(steam.path(), 2, "Eac", "EasyAntiCheat");
        install(steam.path(), 3, "Deep", "Binaries/BattlEye");
        install(steam.path(), 4, "Plain", "data");
        let games = list(Some(steam.path()), &[], "e");
        let tags: Vec<_> = games.iter().map(|g| (g.name.as_str(), g.anti_cheat)).collect();
        assert!(tags.contains(&("Counter-Strike 2", Some("VAC"))));
        assert!(tags.contains(&("Eac", Some("EAC"))));
        assert!(tags.contains(&("Deep", Some("BattlEye"))));
        assert!(list(Some(steam.path()), &[], "plain")[0].anti_cheat.is_none());
    }
}
