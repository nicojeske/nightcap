//! Which processes to capture for which Track, where sound is captured per process (Windows' process
//! loopback): each process that plays is in exactly one capture, or its sound would be lost or recorded twice.
//! Platform-neutral.
//!
//! A capture of a process hears that process and its direct children. Windows' documentation speaks of the
//! process tree, but on build 26300 it goes one level deep: a grandchild needs a capture of its own.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::audio::{Track, is_voice_app};
use crate::steam::runs::Process;

/// One capture: the sound of the process `pid` and of its children, on `track`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tap {
    pub track: Track,
    pub pid: u32,
    /// When the process started: tells it from a later one that got the same pid.
    pub created: u64,
}

/// The captures to run now. `game` holds the pids of the Game's processes, `playing` of those that have (had)
/// sound to play. `nightcap` is Nightcap's own program: what runs it (and its window's WebView2) is on no Track.
///
/// The Game comes first, then the voice apps (with what they start), then all other sound. A tree is tapped at
/// its top while that reaches everything in it that plays, so a sound that starts later is heard at once.
/// Deeper down, what plays is tapped itself. A top that holds something of a higher Track (or of Nightcap) is
/// never tapped, in case the capture reaches further than a child.
pub fn taps(
    processes: &[Process],
    game: &HashSet<u32>,
    playing: &HashSet<u32>,
    voice_apps: &[String],
    nightcap: &str,
) -> BTreeSet<Tap> {
    let tree = Tree::new(processes);
    let pids = |wanted: &dyn Fn(&Process) -> bool| -> HashSet<u32> {
        processes.iter().filter(|p| wanted(p)).map(|p| p.pid).collect()
    };
    let voice = pids(&|p| is_voice_app([program(&p.exe)], voice_apps));
    let own = own_processes(processes, nightcap);
    // no capture may be on one of Nightcap's processes or above it
    let above_own: HashSet<u32> = own.iter().flat_map(|&pid| tree.line(pid)).collect();
    // what no capture may hold again, growing with each Track
    let mut taken = HashSet::new();
    let mut out = BTreeSet::new();
    let candidates = [
        (Track::Game, pids(&|p| game.contains(&p.pid))),
        (Track::Voice, pids(&|p| tree.line(p.pid).any(|a| voice.contains(&a)))),
        (Track::Other, pids(&|p| playing.contains(&p.pid))),
    ];
    for (track, mut wanted) in candidates {
        let holds_taken: HashSet<u32> = taken.iter().flat_map(|&pid| tree.line(pid)).chain(above_own.clone()).collect();
        wanted.retain(|&pid| {
            !own.contains(&pid) && !holds_taken.contains(&pid) && !tree.line(pid).any(|a| taken.contains(&a))
        });
        let tops = wanted.iter().filter(|&&pid| !tree.line(pid).skip(1).any(|a| wanted.contains(&a)));
        let mut tapped = HashSet::new();
        for &top in tops {
            let mut heard: Vec<u32> = wanted
                .iter()
                .copied()
                .filter(|&pid| playing.contains(&pid) && tree.line(pid).any(|a| a == top))
                .collect();
            if heard.iter().all(|&pid| tree.line(pid).take(2).any(|a| a == top)) {
                tapped.insert(top);
                continue;
            }
            // from the top down, so a parent's capture is there before its child is looked at
            heard.sort_by_key(|&pid| (tree.line(pid).count(), pid));
            for pid in heard {
                if !tree.line(pid).nth(1).is_some_and(|parent| tapped.contains(&parent)) {
                    tapped.insert(pid);
                }
            }
        }
        out.extend(tapped.into_iter().map(|pid| Tap { track, pid, created: tree.0[&pid].created }));
        // the descendants of these are of this Track too, tapped or not
        taken.extend(wanted);
    }
    out
}

/// Every process running `program_file`, and the WebView2 processes under them. Not by the process tree: a
/// parent link reads as broken once the clock has stepped back. What else Nightcap starts (a browser, say) is
/// not its own.
fn own_processes(processes: &[Process], program_file: &str) -> HashSet<u32> {
    let mut own: HashSet<u32> =
        processes.iter().filter(|p| p.exe.eq_ignore_ascii_case(program_file)).map(|p| p.pid).collect();
    loop {
        let webview = |p: &&Process| program(&p.exe).eq_ignore_ascii_case("msedgewebview2") && own.contains(&p.parent);
        let more: Vec<u32> = processes.iter().filter(webview).map(|p| p.pid).filter(|p| !own.contains(p)).collect();
        if more.is_empty() {
            return own;
        }
        own.extend(more);
    }
}

/// An executable's name without its folder and `.exe`.
pub fn program(exe: &str) -> &str {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    match name.len().checked_sub(4).and_then(|at| name.split_at_checked(at)) {
        Some((stem, ending)) if ending.eq_ignore_ascii_case(".exe") => stem,
        _ => name,
    }
}

/// The processes by pid.
struct Tree<'a>(HashMap<u32, &'a Process>);

impl<'a> Tree<'a> {
    fn new(processes: &'a [Process]) -> Self {
        Tree(processes.iter().map(|p| (p.pid, p)).collect())
    }

    /// `pid` and its ancestors. A process younger than its child only has the pid the parent had.
    fn line(&self, pid: u32) -> impl Iterator<Item = u32> + '_ {
        let parent = |p: &&Process| self.0.get(&p.parent).filter(|a| a.created <= p.created && a.pid != p.pid).copied();
        // bounded, because processes started in the same instant could name each other
        std::iter::successors(self.0.get(&pid).copied(), parent).take(self.0.len()).map(|p| p.pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHTCAP: u32 = 900;

    /// (pid, parent, executable's name); started in the order of their pids.
    fn processes(list: &[(u32, u32, &str)]) -> Vec<Process> {
        list.iter()
            .map(|&(pid, parent, name)| Process {
                pid,
                parent,
                created: u64::from(pid),
                exe: format!(r"C:\Apps\{name}"),
            })
            .collect()
    }

    fn run(list: &[(u32, u32, &str)], game: &[u32], playing: &[u32]) -> Vec<(Track, u32)> {
        let apps = ["Discord", "TeamSpeak", "Mumble"].map(String::from);
        let game = game.iter().copied().collect();
        let playing = playing.iter().copied().collect();
        taps(&processes(list), &game, &playing, &apps, r"C:\Apps\Nightcap.exe")
            .into_iter()
            .map(|t| (t.track, t.pid))
            .collect()
    }

    #[test]
    fn the_game_is_tapped_at_the_top_of_its_tree_while_that_reaches_everything_that_plays() {
        let list = [(10, 1, "launcher.exe"), (11, 10, "game.exe"), (12, 11, "helper.exe"), (13, 2, "other.exe")];
        // the install-folder process 13 has no parent in the Game
        assert_eq!(run(&list, &[10, 11, 12, 13], &[11]), [(Track::Game, 10), (Track::Game, 13)]);
    }

    #[test]
    fn a_grandchild_that_plays_is_tapped_itself() {
        // a capture hears its process and that one's children, no further
        let list = [(10, 1, "launcher.exe"), (11, 10, "launcher.exe"), (12, 11, "game.exe"), (13, 12, "audio.exe")];
        assert_eq!(run(&list, &[10, 11, 12, 13], &[13]), [(Track::Game, 13)]);
        assert_eq!(run(&list, &[10, 11, 12, 13], &[12, 13]), [(Track::Game, 12)]);
        assert_eq!(run(&list, &[10, 11, 12, 13], &[10, 12]), [(Track::Game, 10), (Track::Game, 12)]);
    }

    #[test]
    fn a_voice_apps_helpers_by_other_names_are_on_voice() {
        let list = [(10, 1, "Discord.exe"), (11, 10, "helper.exe"), (12, 11, "audio.exe")];
        assert_eq!(run(&list, &[], &[12]), [(Track::Voice, 12)]);
    }

    #[test]
    fn each_voice_app_is_tapped_once_whether_or_not_it_plays_yet() {
        let list =
            [(10, 1, "Discord.exe"), (11, 10, "Discord.exe"), (20, 1, "mumble.exe"), (30, 1, "ts3client_win64.exe")];
        assert_eq!(run(&list, &[], &[11]), [(Track::Voice, 10), (Track::Voice, 20), (Track::Voice, 30)]);
    }

    #[test]
    fn what_else_plays_goes_on_other_once_per_tree() {
        let list = [(10, 1, "browser.exe"), (11, 10, "browser.exe"), (20, 1, "music.exe"), (30, 1, "silent.exe")];
        assert_eq!(run(&list, &[], &[10, 11, 20]), [(Track::Other, 10), (Track::Other, 20)]);
    }

    #[test]
    fn an_other_tree_holding_the_game_or_a_voice_app_is_not_tapped_but_its_other_sounds_are() {
        // the shell plays a sound and is the parent of everything; so does Steam, the Game's parent
        let list = [
            (1, 0, "explorer.exe"),
            (10, 1, "Discord.exe"),
            (20, 1, "steam.exe"),
            (21, 20, "game.exe"),
            (22, 20, "steamwebhelper.exe"),
            (30, 1, "music.exe"),
        ];
        let got = run(&list, &[21], &[1, 20, 22, 30]);
        assert_eq!(got, [(Track::Game, 21), (Track::Voice, 10), (Track::Other, 22), (Track::Other, 30)]);
    }

    #[test]
    fn nothing_under_the_game_or_a_voice_app_is_tapped_again() {
        let list = [(10, 1, "game.exe"), (11, 10, "Discord.exe"), (20, 1, "Discord.exe"), (21, 20, "updater.exe")];
        assert_eq!(run(&list, &[10], &[10, 11, 20, 21]), [(Track::Game, 10), (Track::Voice, 20)]);
    }

    #[test]
    fn nightcaps_own_sounds_are_on_no_track() {
        let list = [(1, 0, "shell.exe"), (NIGHTCAP, 1, "nightcap.exe"), (901, NIGHTCAP, "nightcap.exe")];
        assert!(run(&list, &[], &[1, NIGHTCAP, 901]).is_empty());
    }

    #[test]
    fn a_nightcap_process_whose_parent_link_is_lost_is_still_on_no_track() {
        // the clock stepped back: the worker is "older" than the main process that started it
        let list = [(700, NIGHTCAP, "nightcap.exe"), (NIGHTCAP, 1, "nightcap.exe")];
        assert!(run(&list, &[], &[700, NIGHTCAP]).is_empty());
    }

    #[test]
    fn nightcaps_webview_is_nightcaps_and_what_else_it_starts_isnt() {
        let list = [
            (NIGHTCAP, 1, "nightcap.exe"),
            (901, NIGHTCAP, "msedgewebview2.exe"),
            (902, 901, "msedgewebview2.exe"),
            (903, NIGHTCAP, "firefox.exe"),
            (904, NIGHTCAP, "game.exe"),
        ];
        let got = run(&list, &[904], &[901, 902, 903, 904]);
        assert_eq!(got, [(Track::Game, 904), (Track::Other, 903)]);
    }

    #[test]
    fn a_parent_pid_that_went_to_a_younger_process_is_no_parent() {
        // 50 is younger than 11: it took the pid of the process that started 11
        let list = [(11, 50, "music.exe"), (50, 1, "Discord.exe")];
        assert_eq!(run(&list, &[], &[11]), [(Track::Voice, 50), (Track::Other, 11)]);
    }
}
