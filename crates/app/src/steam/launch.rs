//! Steam's launch wrapper on Linux (`reaper SteamLaunch AppId=<id> -- <cmd>`) and the forms a Game's appid
//! takes.

/// The appid of the Game a process runs, if its command line is a launch of a Game. An `Install=1` run is an
/// install step, not a Game.
pub fn parse_reaper(argv: &[&[u8]]) -> Option<u32> {
    let program = argv.first()?.rsplit(|&b| b == b'/').next()?;
    let end = argv.iter().position(|a| *a == b"--")?;
    let head = &argv[1..end];
    if program != b"reaper" || !head.contains(&&b"SteamLaunch"[..]) || head.contains(&&b"Install=1"[..]) {
        return None;
    }
    let id = head.iter().find_map(|a| a.strip_prefix(b"AppId="))?;
    let id: i128 = std::str::from_utf8(id).ok()?.parse().ok()?;
    Some(normalize_appid(id)).filter(|&id| id != 0)
}

/// A shortcut's appid comes as the 32-bit id, the 64-bit one (`short << 32 | 0x02000000`) or signed; this is
/// the 32-bit form of any of them.
pub fn normalize_appid(id: i128) -> u32 {
    // a 64-bit id may also come signed, and is then negative
    let id = if id < i128::from(i32::MIN) { i128::from(id as u64) } else { id };
    if id > i128::from(u32::MAX) { (id >> 32) as u32 } else { id as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<&[u8]> {
        s.split(' ').map(str::as_bytes).collect()
    }

    #[test]
    fn a_steam_launch_names_its_game() {
        let a = argv("/home/x/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=730 -- /x/run.sh");
        assert_eq!(parse_reaper(&a), Some(730));
    }

    #[test]
    fn an_install_run_is_not_a_game_start() {
        assert_eq!(parse_reaper(&argv("/s/reaper SteamLaunch AppId=730 Install=1 -- /x/setup")), None);
    }

    #[test]
    fn other_processes_are_not_launches() {
        assert_eq!(parse_reaper(&argv("/usr/bin/bash -c reaper SteamLaunch AppId=1")), None);
        assert_eq!(parse_reaper(&argv("/s/reaper")), None);
        // the game's own arguments after "--" don't count
        assert_eq!(parse_reaper(&argv("/s/reaper SteamLaunch -- game AppId=5")), None);
    }

    #[test]
    fn a_shortcuts_appid_has_one_form() {
        let short = 0x8a3c_1f02_u32;
        assert_eq!(normalize_appid(short.into()), short);
        let long = u64::from(short) << 32 | 0x0200_0000;
        assert_eq!(normalize_appid(long.into()), short);
        assert_eq!(normalize_appid((long as i64).into()), short);
        assert_eq!(normalize_appid((short as i32).into()), short);
        let argv = argv("/s/reaper SteamLaunch AppId=-1975771390 -- g");
        assert_eq!(parse_reaper(&argv), Some(-1975771390_i32 as u32));
    }
}
