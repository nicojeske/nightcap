//! The Games running on Windows and the processes they are made of. Steam says which appid runs
//! (`RunningAppID`); a Game's processes are what was started during the run from the Game's own folder, and
//! everything those start (its process tree). Platform-neutral: the Windows side brings the registry value
//! and the process list.

use std::collections::{BTreeSet, HashMap, HashSet};

/// How long before Nightcap saw a run begin its first process may have started, in 100 ns ticks: 2 s.
const SLACK: u64 = 20_000_000;
/// How far the wall clock must fall behind the steady one to count as set back, in 100 ns ticks: 1 s. The
/// two are read one after the other, so they never agree exactly.
const STEP: u64 = 10_000_000;

/// A process as the system lists it.
#[derive(Clone, Debug)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// When it started, in 100 ns ticks of the system's clock.
    pub created: u64,
    /// Its executable's full path; empty if it can't be read.
    pub exe: String,
}

/// A moment, on both of the system's clocks, in 100 ns ticks.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    /// The clock processes' start times are in. It can be set, also backwards.
    pub wall: u64,
    /// A clock that only runs forward, from any origin.
    pub steady: u64,
}

/// One run of a Game.
pub struct Run {
    /// Tells this run from every other, also of the same Game.
    pub id: u64,
    pub appid: u32,
    /// Only processes started since then can be the Game's.
    since: u64,
    /// Processes that were older than the run when seen: a clock set back later must not make them the Game's.
    older: HashSet<(u32, u64)>,
    /// How far the clock was set back during the run: a child may look that much older than its parent.
    stepped: u64,
    /// The Game's own folder, if Steam's files name one.
    folder: Option<String>,
    /// The Game's live processes: pid to start time.
    members: HashMap<u32, u64>,
}

impl Run {
    pub fn pids(&self) -> impl Iterator<Item = u32> + '_ {
        self.members.keys().copied()
    }

    fn update(&mut self, processes: &[Process], steam: Option<u32>, steam_dir: &str) {
        self.members.retain(|pid, created| processes.iter().any(|p| p.pid == *pid && p.created == *created));
        // what Steam starts counts only until the Game is there: later it may open a browser for a link
        let launching = self.members.is_empty();
        loop {
            let mut grew = false;
            for p in processes {
                if p.created < self.since {
                    self.older.insert((p.pid, p.created));
                    continue;
                }
                if self.older.contains(&(p.pid, p.created)) || self.members.contains_key(&p.pid) || Some(p.pid) == steam
                {
                    continue;
                }
                let exe = windows_path(&p.exe);
                let own = self.folder.as_deref().is_some_and(|f| under(&exe, f));
                let child = self.members.get(&p.parent).is_some_and(|&parent| parent <= p.created + self.stepped);
                let launched = launching
                    && Some(p.parent) == steam
                    && !exe.is_empty()
                    && (!under(&exe, steam_dir) || under(&exe, &format!(r"{steam_dir}\steamapps\common")));
                if own || child || launched {
                    self.members.insert(p.pid, p.created);
                    grew = true;
                }
            }
            if !grew {
                return;
            }
        }
    }
}

/// A Windows path in one spelling: Windows ignores case and takes both separators.
fn windows_path(path: &str) -> String {
    path.replace('/', r"\").trim_end_matches('\\').to_lowercase()
}

fn under(exe: &str, folder: &str) -> bool {
    exe.strip_prefix(folder).is_some_and(|rest| rest.starts_with('\\'))
}

/// The Game runs going on.
pub struct Runs {
    steam_dir: String,
    /// Oldest first.
    runs: Vec<Run>,
    started: u64,
    looked: bool,
    /// The wall clock minus the steady one, to notice the wall clock being set back.
    offset: i128,
}

impl Runs {
    /// For the Steam installed in `steam_dir`.
    pub fn new(steam_dir: &str) -> Runs {
        Runs { steam_dir: windows_path(steam_dir), runs: vec![], started: 0, looked: false, offset: 0 }
    }

    /// Takes in what the system says at `now`: `running` is Steam's `RunningAppID` (0: none), `steam` the
    /// pid of the running Steam client, if there is one, and `folder` names a Game's own folder.
    /// The first call also finds a Game that was running before it.
    pub fn update(
        &mut self,
        running: u32,
        steam: Option<u32>,
        now: Now,
        processes: &[Process],
        folder: impl Fn(u32) -> Option<String>,
    ) {
        self.follow_clock(now);
        // Steam's value can be left over from a Steam that died
        let running = if steam.is_some() { running } else { 0 };
        if running != 0 && !self.runs.iter().any(|r| r.appid == running) {
            self.started += 1;
            self.runs.push(Run {
                id: self.started,
                appid: running,
                since: if self.looked { now.wall.saturating_sub(SLACK) } else { 0 },
                folder: folder(running).map(|f| windows_path(&f)),
                older: HashSet::new(),
                stepped: 0,
                members: HashMap::new(),
            });
        }
        self.looked = true;
        for run in &mut self.runs {
            let steam = steam.filter(|_| run.appid == running);
            run.update(processes, steam, &self.steam_dir);
        }
        self.runs.retain(|r| r.appid == running || !r.members.is_empty());
    }

    /// Start times are on the wall clock: if that was set back, what starts from now on looks older than
    /// the runs going on, so they move back with it.
    fn follow_clock(&mut self, now: Now) {
        let offset = i128::from(now.wall) - i128::from(now.steady);
        let back = u64::try_from(self.offset - offset).unwrap_or(0);
        if self.looked && back > STEP {
            for run in &mut self.runs {
                run.since = run.since.saturating_sub(back);
                run.stepped = run.stepped.saturating_add(back);
            }
        }
        if back > STEP || offset > self.offset || !self.looked {
            self.offset = offset;
        }
    }

    /// The newest run that has a process and isn't of a Skipped game: the one to record.
    pub fn newest(&self, skipped: &BTreeSet<u32>) -> Option<&Run> {
        self.runs.iter().rev().find(|r| !r.members.is_empty() && !skipped.contains(&r.appid))
    }

    /// Whether any run is going on, so the processes need looking at.
    pub fn any(&self) -> bool {
        !self.runs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEAM_DIR: &str = r"C:\Program Files (x86)\Steam";
    const GAME_DIR: &str = r"C:\Program Files (x86)\Steam\steamapps\common\Fake Game";
    const STEAM: u32 = 4;
    const NONE: BTreeSet<u32> = BTreeSet::new();
    /// 100 ns ticks per second.
    const S: u64 = 10_000_000;

    fn process(pid: u32, parent: u32, created: u64, exe: &str) -> Process {
        Process { pid, parent, created, exe: exe.into() }
    }

    /// Second `t / S` on a system whose clock was never set.
    fn at(t: u64) -> Now {
        Now { wall: t, steady: t }
    }

    fn steam() -> Process {
        process(STEAM, 1, S, &format!(r"{STEAM_DIR}\steam.exe"))
    }

    fn folders(appid: u32) -> Option<String> {
        match appid {
            10 => Some(GAME_DIR.into()),
            20 => Some(r"D:\Games\Other Game".into()),
            _ => None,
        }
    }

    fn pids(run: Option<&Run>) -> Vec<u32> {
        let mut pids: Vec<u32> = run.map(|r| r.pids().collect()).unwrap_or_default();
        pids.sort();
        pids
    }

    /// Runs that have already seen an idle Steam at second 100.
    fn idle() -> Runs {
        let mut runs = Runs::new(STEAM_DIR);
        runs.update(0, Some(STEAM), at(100 * S), &[steam()], folders);
        runs
    }

    #[test]
    fn no_game_while_steam_says_none_runs() {
        assert!(idle().newest(&NONE).is_none());
    }

    #[test]
    fn a_games_processes_are_those_from_its_folder_and_their_tree() {
        let mut runs = idle();
        let procs = [
            steam(),
            // started by a shell, as a launcher that already ran would start it; any spelling of the path
            process(50, 7, 101 * S, &format!("{}/Bin/game.exe", GAME_DIR.to_uppercase())),
            process(51, 50, 102 * S, r"C:\Temp\child.exe"),
            process(52, 51, 103 * S, r"C:\Temp\grandchild.exe"),
            process(60, 7, 101 * S, r"C:\Program Files\Browser\browser.exe"),
        ];
        runs.update(10, Some(STEAM), at(103 * S), &procs, folders);
        let run = runs.newest(&NONE).unwrap();
        assert_eq!(run.appid, 10);
        assert_eq!(pids(Some(run)), [50, 51, 52]);
    }

    #[test]
    fn what_ran_from_the_folder_before_the_run_is_not_the_game() {
        let mut runs = idle();
        let procs = [steam(), process(40, 7, 90 * S, &format!(r"{GAME_DIR}\voice.exe"))];
        runs.update(10, Some(STEAM), at(110 * S), &procs, folders);
        assert_eq!(pids(runs.newest(&NONE)), [] as [u32; 0]);
    }

    #[test]
    fn a_game_already_running_at_start_is_found() {
        let mut runs = Runs::new(STEAM_DIR);
        let procs = [steam(), process(40, 7, 90 * S, &format!(r"{GAME_DIR}\game.exe"))];
        runs.update(10, Some(STEAM), at(500 * S), &procs, folders);
        assert_eq!(pids(runs.newest(&NONE)), [40]);
    }

    #[test]
    fn a_reused_parent_pid_does_not_adopt_older_processes() {
        let mut runs = idle();
        let procs = [
            steam(),
            process(50, 7, 105 * S, &format!(r"{GAME_DIR}\game.exe")),
            // its parent died long ago, and the game got that pid
            process(51, 50, 104 * S, r"C:\Temp\unrelated.exe"),
        ];
        runs.update(10, Some(STEAM), at(106 * S), &procs, folders);
        assert_eq!(pids(runs.newest(&NONE)), [50]);
    }

    #[test]
    fn what_steam_starts_for_the_game_is_it_even_outside_its_folder() {
        let mut runs = idle();
        let procs = [
            steam(),
            process(30, STEAM, 101 * S, &format!(r"{STEAM_DIR}\GameOverlayUI.exe")),
            process(31, STEAM, 101 * S, r"C:\Elsewhere\game.exe"),
        ];
        runs.update(10, Some(STEAM), at(101 * S), &procs, folders);
        assert_eq!(pids(runs.newest(&NONE)), [31]);
    }

    #[test]
    fn what_steam_starts_once_the_game_runs_is_not_it() {
        let mut runs = idle();
        let mut procs = vec![steam(), process(50, STEAM, 101 * S, &format!(r"{GAME_DIR}\game.exe"))];
        runs.update(10, Some(STEAM), at(101 * S), &procs, folders);
        // a link clicked in Steam opens the browser
        procs.push(process(60, STEAM, 150 * S, r"C:\Program Files\Browser\browser.exe"));
        runs.update(10, Some(STEAM), at(150 * S), &procs, folders);
        assert_eq!(pids(runs.newest(&NONE)), [50]);
    }

    #[test]
    fn a_run_lasts_as_long_as_its_processes_even_without_steam() {
        let mut runs = idle();
        let game = process(50, 7, 101 * S, &format!(r"{GAME_DIR}\game.exe"));
        runs.update(10, Some(STEAM), at(101 * S), &[steam(), game.clone()], folders);
        // Steam restarts
        runs.update(0, None, at(110 * S), std::slice::from_ref(&game), folders);
        assert_eq!(pids(runs.newest(&NONE)), [50]);
        runs.update(0, None, at(120 * S), &[], folders);
        assert!(runs.newest(&NONE).is_none());
    }

    #[test]
    fn a_launcher_that_left_keeps_its_children_in_the_game() {
        let mut runs = idle();
        let launcher = process(50, 7, 101 * S, &format!(r"{GAME_DIR}\launcher.exe"));
        let game = process(51, 50, 102 * S, r"C:\Temp\game.exe");
        runs.update(10, Some(STEAM), at(102 * S), &[steam(), launcher, game.clone()], folders);
        runs.update(10, Some(STEAM), at(110 * S), &[steam(), game], folders);
        assert_eq!(pids(runs.newest(&NONE)), [51]);
    }

    #[test]
    fn a_dead_steams_leftover_value_starts_nothing() {
        let mut runs = idle();
        runs.update(10, None, at(101 * S), &[process(50, 7, 101 * S, &format!(r"{GAME_DIR}\game.exe"))], folders);
        assert!(runs.newest(&NONE).is_none());
    }

    #[test]
    fn the_newest_game_wins_and_the_first_one_returns_when_it_ends() {
        let mut runs = idle();
        let a = process(50, 7, 101 * S, &format!(r"{GAME_DIR}\game.exe"));
        let b = process(70, 7, 120 * S, r"D:\Games\Other Game\b.exe");
        runs.update(10, Some(STEAM), at(101 * S), &[steam(), a.clone()], folders);
        let first = runs.newest(&NONE).unwrap().id;
        runs.update(20, Some(STEAM), at(120 * S), &[steam(), a.clone(), b], folders);
        assert_eq!(runs.newest(&NONE).unwrap().appid, 20);
        // B is gone; Steam's value may still name it
        runs.update(20, Some(STEAM), at(130 * S), &[steam(), a], folders);
        assert_eq!((runs.newest(&NONE).unwrap().appid, runs.newest(&NONE).unwrap().id), (10, first));
    }

    #[test]
    fn a_skipped_game_is_as_if_it_didnt_run() {
        let mut runs = idle();
        let a = process(50, 7, 101 * S, &format!(r"{GAME_DIR}\game.exe"));
        let b = process(70, 7, 120 * S, r"D:\Games\Other Game\b.exe");
        runs.update(10, Some(STEAM), at(101 * S), &[steam(), a.clone()], folders);
        runs.update(20, Some(STEAM), at(120 * S), &[steam(), a, b], folders);
        assert_eq!(runs.newest(&BTreeSet::from([20])).unwrap().appid, 10);
        assert!(runs.newest(&BTreeSet::from([10, 20])).is_none());
    }

    #[test]
    fn the_same_game_started_again_is_a_new_run() {
        let mut runs = idle();
        let game = |pid, at| process(pid, 7, at, &format!(r"{GAME_DIR}\game.exe"));
        runs.update(10, Some(STEAM), at(101 * S), &[steam(), game(50, 101 * S)], folders);
        let first = runs.newest(&NONE).unwrap().id;
        runs.update(0, Some(STEAM), at(110 * S), &[steam()], folders);
        runs.update(10, Some(STEAM), at(120 * S), &[steam(), game(80, 120 * S)], folders);
        assert_ne!(runs.newest(&NONE).unwrap().id, first);
    }

    /// A moment at second `steady / S` of a system whose wall clock was since set back by `back`.
    fn stepped(steady: u64, back: u64) -> Now {
        Now { wall: steady - back, steady }
    }

    #[test]
    fn a_clock_set_back_before_the_games_process_starts_loses_no_game() {
        let mut runs = idle();
        // Steam says the Game runs; only then is the clock set back, and only then does the Game start
        runs.update(10, Some(STEAM), at(300 * S), &[steam()], folders);
        let game = process(50, 7, 102 * S, &format!(r"{GAME_DIR}\game.exe"));
        runs.update(10, Some(STEAM), stepped(302 * S, 200 * S), &[steam(), game], folders);
        assert_eq!(pids(runs.newest(&NONE)), [50]);
    }

    #[test]
    fn a_clock_set_back_does_not_make_an_older_process_the_games() {
        let mut runs = idle();
        let older = process(40, 7, 90 * S, &format!(r"{GAME_DIR}\voice.exe"));
        runs.update(10, Some(STEAM), at(300 * S), &[steam(), older.clone()], folders);
        runs.update(10, Some(STEAM), stepped(302 * S, 250 * S), &[steam(), older], folders);
        assert_eq!(pids(runs.newest(&NONE)), [] as [u32; 0]);
    }

    #[test]
    fn a_launcher_keeps_the_children_it_starts_after_the_clock_is_set_back() {
        let mut runs = idle();
        let launcher = process(50, 7, 301 * S, &format!(r"{GAME_DIR}\launcher.exe"));
        runs.update(10, Some(STEAM), at(301 * S), &[steam(), launcher.clone()], folders);
        let game = process(51, 50, 103 * S, r"C:\Temp\game.exe");
        runs.update(10, Some(STEAM), stepped(303 * S, 200 * S), &[steam(), launcher, game], folders);
        assert_eq!(pids(runs.newest(&NONE)), [50, 51]);
    }
}
