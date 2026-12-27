//! Tells the layers which Games are Skipped games: while one is, its address is bound (`protocol::skip_address`)
//! and the layer in it doesn't connect.

use std::collections::{BTreeSet, HashMap};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use anyhow::{Result, bail};

use super::protocol;

pub struct Skips {
    uid: u32,
    marks: HashMap<u32, OwnedFd>,
}

impl Skips {
    /// For the layers of user `uid`.
    pub fn new(uid: u32) -> Skips {
        Skips { uid, marks: HashMap::new() }
    }

    /// Says that exactly `games` are Skipped games.
    pub fn set(&mut self, games: &BTreeSet<u32>) {
        self.marks.retain(|appid, _| games.contains(appid));
        for &appid in games {
            if self.marks.contains_key(&appid) {
                continue;
            }
            match mark(self.uid, appid) {
                Ok(socket) => {
                    self.marks.insert(appid, socket);
                }
                // the Game is still not recorded, only its layer connects
                Err(e) => log::warn!("can't tell the layer to stay out of game {appid}: {e:#}"),
            }
        }
    }
}

fn mark(uid: u32, appid: u32) -> Result<OwnedFd> {
    let (address, length) = protocol::skip_address(uid, appid);
    // SAFETY: plain socket calls with an address of the given length
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            bail!("no socket: {}", std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        if libc::bind(fd.as_raw_fd(), (&address as *const libc::sockaddr_un).cast(), length) < 0 {
            bail!("{}", std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // a user of the tests' own, so a running Nightcap's addresses aren't in the way
    fn uid(test: u32) -> u32 {
        std::process::id() * 8 + test
    }

    #[test]
    fn the_layer_sees_which_games_are_skipped() {
        let uid = uid(1);
        let mut skips = Skips::new(uid);
        assert!(!protocol::is_skipped(uid, 730));
        skips.set(&BTreeSet::from([730, 3_000_000_000]));
        assert!(protocol::is_skipped(uid, 730) && protocol::is_skipped(uid, 3_000_000_000));
        assert!(!protocol::is_skipped(uid, 620));
        skips.set(&BTreeSet::from([620]));
        assert!(protocol::is_skipped(uid, 620) && !protocol::is_skipped(uid, 730));
        drop(skips);
        assert!(!protocol::is_skipped(uid, 620), "gone with Nightcap");
    }

    #[test]
    fn a_process_knows_its_games_appid() {
        assert_eq!(protocol::game_appid(b"730", b"730"), 730);
        // a shortcut: SteamAppId 0, SteamGameId the 64-bit id
        let long = (u64::from(0x8a3c_1f02_u32) << 32 | 0x0200_0000).to_string();
        assert_eq!(protocol::game_appid(b"0", long.as_bytes()), 0x8a3c_1f02);
        assert_eq!(protocol::game_appid(b"", b""), 0);
    }
}
