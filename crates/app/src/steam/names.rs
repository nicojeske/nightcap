//! Game names, from the files Steam keeps: a store game's `appmanifest_<id>.acf`, a shortcut's entry in
//! `userdata/<account>/config/shortcuts.vdf`.

use std::path::{Path, PathBuf};

use super::launch::normalize_appid;
use super::vdf;

/// The name of the Game `appid` in the Steam installation at `steam`, if Steam has one.
pub fn game_name(steam: &Path, appid: u32) -> Option<String> {
    manifest(steam, appid)
        .and_then(|(_, acf)| vdf_value(&acf, "name"))
        .or_else(|| shortcut(steam, appid).map(|s| s.name))
}

/// The Game's own folder: a store game's install folder, or the folder of a shortcut's executable.
pub fn game_folder(steam: &Path, appid: u32) -> Option<PathBuf> {
    if let Some((library, acf)) = manifest(steam, appid) {
        return vdf_value(&acf, "installdir").map(|dir| library.join("steamapps").join("common").join(dir));
    }
    let exe = shortcut(steam, appid)?.exe;
    // Steam writes the path quoted, a Windows one with backslashes
    let exe = exe.trim_matches('"');
    let end = exe.rfind(['/', '\\'])?;
    Some(PathBuf::from(&exe[..end])).filter(|folder| !folder.as_os_str().is_empty())
}

/// A store game's `appmanifest`, and the library it is in.
fn manifest(steam: &Path, appid: u32) -> Option<(PathBuf, String)> {
    libraries(steam).into_iter().find_map(|library| {
        let acf = library.join("steamapps").join(format!("appmanifest_{appid}.acf"));
        let text = std::fs::read_to_string(acf).ok()?;
        Some((library, text))
    })
}

fn shortcut(steam: &Path, appid: u32) -> Option<Shortcut> {
    let accounts = std::fs::read_dir(steam.join("userdata")).ok()?;
    accounts
        .filter_map(|a| std::fs::read(a.ok()?.path().join("config/shortcuts.vdf")).ok())
        .find_map(|data| parse_shortcuts(&data).into_iter().find(|s| s.appid == appid))
}

/// The Steam installation and every other library `libraryfolders.vdf` names.
fn libraries(steam: &Path) -> Vec<PathBuf> {
    let mut out = vec![steam.to_owned()];
    let Ok(text) = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")) else {
        return out;
    };
    let Ok(vdf) = keyvalues_parser::parse(&text) else { return out };
    if let Some(folders) = vdf.value.get_obj() {
        for values in folders.values() {
            for folder in values.iter().filter_map(|v| v.get_obj()) {
                if let Some(path) = folder.get("path").and_then(|p| p.first()).and_then(|p| p.get_str()) {
                    out.push(PathBuf::from(path));
                }
            }
        }
    }
    out
}

/// The string `key` of the document's one top-level object.
fn vdf_value(text: &str, key: &str) -> Option<String> {
    let vdf = keyvalues_parser::parse(text).ok()?;
    let value = vdf.value.get_obj()?.get(key)?.first()?.get_str()?;
    Some(value.to_owned())
}

/// A non-Steam game the user added to Steam.
#[derive(Debug, PartialEq)]
pub struct Shortcut {
    pub appid: u32,
    pub name: String,
    /// As Steam keeps it: the executable, usually in quotes.
    pub exe: String,
}

/// The shortcuts in a `shortcuts.vdf`; nothing for a file that isn't one.
pub fn parse_shortcuts(data: &[u8]) -> Vec<Shortcut> {
    let Some(root) = vdf::parse(data) else { return vec![] };
    let Some(shortcuts) =
        root.iter().find_map(|(k, v)| k.eq_ignore_ascii_case("shortcuts").then(|| v.tree()).flatten())
    else {
        return vec![];
    };
    shortcuts
        .iter()
        .filter_map(|(_, entry)| {
            let fields = entry.tree()?;
            let field = |name: &str| fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v);
            let name = field("appname")?.str()?.to_owned();
            let exe = field("exe").and_then(|v| v.str()).unwrap_or_default().to_owned();
            let appid = match field("appid").and_then(|v| v.int()) {
                Some(id) => normalize_appid(id.into()),
                None if exe.is_empty() => return None,
                None => shortcut_appid(&exe, &name),
            };
            Some(Shortcut { appid, name, exe })
        })
        .collect()
}

/// Steam's appid for a shortcut: the CRC-32 (as in zlib) of its exe and name, with the top bit set.
pub fn shortcut_appid(exe: &str, name: &str) -> u32 {
    let mut crc = !0_u32;
    for byte in exe.bytes().chain(name.bytes()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc | 0x8000_0000
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A binary VDF as Steam writes shortcuts.vdf: type byte, key, value; 0 opens a subtree, 8 closes one.
    fn shortcuts() -> Vec<u8> {
        let mut v = vec![];
        v.extend(b"\x00shortcuts\x00");
        v.extend(b"\x000\x00");
        v.extend(b"\x02appid\x00");
        v.extend((-1_975_771_390_i32).to_le_bytes());
        v.extend(b"\x01AppName\x00My Game\x00");
        v.extend(b"\x01exe\x00\"/games/my/game\"\x00");
        v.extend(b"\x00tags\x00\x010\x00favorite\x00\x08");
        v.extend(b"\x08");
        v.extend(b"\x001\x00");
        v.extend(b"\x01appname\x00Older Entry\x00");
        v.extend(b"\x01Exe\x00\"/games/old\"\x00");
        v.extend(b"\x08\x08\x08");
        v
    }

    #[test]
    fn a_shortcut_is_named_by_its_entry() {
        let found = parse_shortcuts(&shortcuts());
        assert_eq!((found[0].appid, found[0].name.as_str()), (-1_975_771_390_i32 as u32, "My Game"));
    }

    #[test]
    fn a_shortcut_without_a_stored_appid_gets_steams_one() {
        let old = &parse_shortcuts(&shortcuts())[1];
        assert_eq!((old.appid, old.name.as_str()), (shortcut_appid("\"/games/old\"", "Older Entry"), "Older Entry"));
    }

    #[test]
    fn the_appid_is_the_crc_of_exe_and_name_with_the_top_bit_set() {
        // CRC-32 of "123456789" is 0xCBF43926 (the check value of the algorithm)
        assert_eq!(shortcut_appid("1234", "56789"), 0xCBF4_3926);
    }

    #[test]
    fn garbage_is_no_shortcuts() {
        assert!(parse_shortcuts(b"\x00shortcuts\x00\x07x").is_empty());
        assert!(parse_shortcuts(&[0; 10_000]).is_empty());
        assert!(parse_shortcuts(b"").is_empty());
    }

    #[test]
    fn names_come_from_any_library_and_from_shortcuts() {
        let dir = tempfile::tempdir().unwrap();
        let steam = dir.path().join("steam");
        let other = dir.path().join("lib2");
        for d in [steam.join("steamapps"), other.join("steamapps"), steam.join("userdata/123/config")] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            steam.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\"0\"\n{{\n\"path\" \"{}\"\n}}\n\"1\"\n{{\n\"path\" \"{}\"\n}}\n}}\n",
                steam.display(),
                other.display()
            ),
        )
        .unwrap();
        fs::write(
            other.join("steamapps/appmanifest_42.acf"),
            "\"AppState\"\n{\n\"appid\" \"42\"\n\"name\" \"The Game: \\\"II\\\"\"\n\"installdir\" \"TheGame\"\n}\n",
        )
        .unwrap();
        fs::write(steam.join("userdata/123/config/shortcuts.vdf"), shortcuts()).unwrap();
        assert_eq!(game_name(&steam, 42).as_deref(), Some("The Game: \"II\""));
        assert_eq!(game_name(&steam, -1_975_771_390_i32 as u32).as_deref(), Some("My Game"));
        assert_eq!(game_name(&steam, 7), None);
        assert_eq!(game_folder(&steam, 42), Some(other.join("steamapps/common/TheGame")));
        assert_eq!(game_folder(&steam, -1_975_771_390_i32 as u32), Some(PathBuf::from("/games/my")));
        assert_eq!(game_folder(&steam, 7), None);
    }
}
