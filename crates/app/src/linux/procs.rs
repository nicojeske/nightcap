//! The Games running and the processes they are made of, from `/proc`: a Game runs while its
//! `reaper SteamLaunch AppId=<id>` lives, and its processes are reaper's descendants.

use std::collections::{HashMap, HashSet};
use std::fs;

use crate::steam::launch::parse_reaper;

/// A running Game.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Launch {
    /// reaper's.
    pub pid: u32,
    pub appid: u32,
    /// When reaper started, in clock ticks since boot: the newest Game is recorded.
    pub started: u64,
}

/// Looks for launches, reading each process's command line once it has settled.
#[derive(Default)]
pub struct Scanner {
    /// Processes that have been looked at twice and are no launch.
    others: HashSet<u32>,
    seen: HashSet<u32>,
}

impl Scanner {
    pub fn scan(&mut self) -> Vec<Launch> {
        let Ok(dir) = fs::read_dir("/proc") else { return vec![] };
        let pids: HashSet<u32> = dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect();
        self.others.retain(|p| pids.contains(p));
        self.seen.retain(|p| pids.contains(p));
        let mut out = vec![];
        for &pid in &pids {
            if self.others.contains(&pid) {
                continue;
            }
            match launch(pid) {
                Some(l) => out.push(l),
                // a process may still be about to exec reaper: look a second time
                None if !self.seen.insert(pid) => {
                    self.others.insert(pid);
                }
                None => {}
            }
        }
        out
    }
}

fn launch(pid: u32) -> Option<Launch> {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv: Vec<&[u8]> = cmdline.split(|&b| b == 0).collect();
    let appid = parse_reaper(&argv)?;
    let (_, started) = stat(pid)?;
    Some(Launch { pid, appid, started })
}

/// A process's parent and start time.
fn stat(pid: u32) -> Option<(u32, u64)> {
    parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// `pid (comm) state ppid … starttime …`; comm may hold spaces and parentheses.
fn parse_stat(stat: &str) -> Option<(u32, u64)> {
    let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

/// A process's name, as the kernel keeps it (15 characters).
pub fn comm(pid: u32) -> Option<String> {
    Some(fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim_end_matches('\n').to_string())
}

/// Whether a process was started with Nightcap's layer turned off (`NIGHTCAP_DISABLE=1`).
pub fn opted_out(pid: u32) -> bool {
    let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    env.split(|&b| b == 0).any(|v| v == b"NIGHTCAP_DISABLE=1")
}

/// The names of `root` and every process below it, by pid: a Game's processes are reaper's tree.
pub fn tree(root: u32) -> HashMap<u32, String> {
    let Ok(dir) = fs::read_dir("/proc") else { return HashMap::new() };
    let pids = dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok());
    let parents: HashMap<u32, u32> = pids.filter_map(|p| Some((p, stat(p)?.0))).collect();
    let launch = HashMap::from([(root, Launch { pid: root, appid: 0, started: 0 })]);
    parents
        .keys()
        .filter(|&&p| game_above(p, &launch, |p| parents.get(&p).copied()).is_some())
        .filter_map(|&p| Some((p, comm(p)?)))
        .collect()
}

/// The launch `pid` runs under, if it runs under one.
pub fn game_of(pid: u32, launches: &[Launch]) -> Option<Launch> {
    let by_pid: HashMap<u32, Launch> = launches.iter().map(|l| (l.pid, *l)).collect();
    game_above(pid, &by_pid, |p| stat(p).map(|(parent, _)| parent))
}

fn game_above(pid: u32, launches: &HashMap<u32, Launch>, parent: impl Fn(u32) -> Option<u32>) -> Option<Launch> {
    let mut at = pid;
    for _ in 0..64 {
        if let Some(&l) = launches.get(&at) {
            return Some(l);
        }
        at = parent(at)?;
        if at <= 1 {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_is_read_past_a_name_with_spaces() {
        let stat = "42 (a ) game) S 7 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 98765 1 1";
        assert_eq!(parse_stat(stat), Some((7, 98765)));
    }

    #[test]
    fn a_games_processes_are_reapers_descendants() {
        let launch = Launch { pid: 10, appid: 5, started: 1 };
        let launches = HashMap::from([(10, launch)]);
        let parent = |p| match p {
            30 => Some(20),
            20 => Some(10),
            99 => Some(1),
            _ => None,
        };
        assert_eq!(game_above(30, &launches, parent), Some(launch));
        assert_eq!(game_above(10, &launches, parent), Some(launch));
        assert_eq!(game_above(99, &launches, parent), None);
    }

    #[test]
    fn a_tree_is_a_process_and_what_it_started() {
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let tree = tree(std::process::id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(tree.get(&child.id()).map(String::as_str), Some("sleep"));
        assert!(tree.contains_key(&std::process::id()));
        assert!(!tree.contains_key(&1));
    }
}
