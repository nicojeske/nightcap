//! What Nightcap reads of the Steam user's own settings: the Marker key and the client's language.

use std::path::Path;

/// `GameRecording/MarkerKey` of the account that used Steam last.
pub fn marker_key(steam: &Path) -> Option<String> {
    let accounts = std::fs::read_dir(steam.join("userdata")).ok()?;
    let newest = accounts
        .filter_map(|a| {
            let file = a.ok()?.path().join("config/localconfig.vdf");
            Some((std::fs::metadata(&file).ok()?.modified().ok()?, file))
        })
        .max_by_key(|(modified, _)| *modified)?;
    marker_key_in(&String::from_utf8_lossy(&std::fs::read(newest.1).ok()?))
}

fn marker_key_in(localconfig: &str) -> Option<String> {
    value(localconfig, &["GameRecording", "MarkerKey"])
}

/// The Steam client's language (`english`, `german`, ...), from Linux' `~/.steam/registry.vdf`.
pub fn language(home: &Path) -> Option<String> {
    language_in(&std::fs::read_to_string(home.join(".steam/registry.vdf")).ok()?)
}

fn language_in(registry: &str) -> Option<String> {
    value(registry, &["HKCU", "Software", "Valve", "Steam", "language"])
}

/// The string at `path` under the root of a text VDF file. Keys match as Steam does, without case.
fn value(vdf: &str, path: &[&str]) -> Option<String> {
    let parsed = keyvalues_parser::parse(vdf).ok()?;
    let mut value = &parsed.value;
    for key in path {
        let (_, values) = value.get_obj()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?;
        value = values.first()?;
    }
    value.get_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALCONFIG: &str = "\"UserLocalConfigStore\"\n{\n\t\"GameRecording\"\n\t{\n\t\t\"MarkerKey\"\t\t\"KEY_PAD_MINUS\"\n\t\t\"InstantClipKey\"\t\t\"Ctrl\tKEY_F11\"\n\t}\n}\n";

    #[test]
    fn the_marker_key_is_read_from_localconfig_vdf() {
        assert_eq!(marker_key_in(LOCALCONFIG).as_deref(), Some("KEY_PAD_MINUS"));
        // Steam's keys are not case-sensitive
        assert_eq!(marker_key_in(&LOCALCONFIG.to_lowercase()).as_deref(), Some("key_pad_minus"));
        assert_eq!(marker_key_in("\"UserLocalConfigStore\"\n{\n}\n"), None);
        assert_eq!(marker_key_in("garbage"), None);
    }

    #[test]
    fn the_newest_localconfig_of_the_accounts_decides() {
        let steam = tempfile::tempdir().unwrap();
        assert_eq!(marker_key(steam.path()), None);
        for (account, key, age) in [("1", "KEY_F1", 100), ("2", "KEY_F2", 0)] {
            let dir = steam.path().join("userdata").join(account).join("config");
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("localconfig.vdf");
            std::fs::write(&file, LOCALCONFIG.replace("KEY_PAD_MINUS", key)).unwrap();
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::File::options().write(true).open(file).unwrap().set_modified(when).unwrap();
        }
        assert_eq!(marker_key(steam.path()).as_deref(), Some("KEY_F2"));
    }

    #[test]
    fn the_language_is_read_from_registry_vdf() {
        let vdf = "\"Registry\"\n{\n\t\"HKCU\"\n\t{\n\t\t\"Software\"\n\t\t{\n\t\t\t\"Valve\"\n\t\t\t{\n\t\t\t\t\"Steam\"\n\t\t\t\t{\n\t\t\t\t\t\"language\"\t\t\"german\"\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n";
        assert_eq!(language_in(vdf).as_deref(), Some("german"));
        assert_eq!(language_in("\"Registry\"\n{\n}\n"), None);
    }
}
