//! The rules for the Game window, the same on both platforms: which window is recorded, how long a
//! Recording waits for one that is gone, and when Nightcap says it can't capture a Game. Platform-neutral:
//! the platforms bring the windows and the clock.

use std::time::{Duration, Instant};

/// Smaller windows are helpers and popouts.
pub const SMALLEST: (u32, u32) = (320, 240);

/// Whether a window of this size can be the Game window.
pub fn qualifies(width: u32, height: u32) -> bool {
    width >= SMALLEST.0 && height >= SMALLEST.1
}

pub fn area(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height)
}

/// The window being recorded.
#[derive(Clone, Copy, Debug)]
pub struct Current {
    pub area: u64,
    /// Whether it is still there.
    pub there: bool,
}

/// The window to record instead of `current`: one that is larger, or the largest if `current` is gone or
/// there is none. `others` are the qualifying windows showing frames, but for `current`, with their areas.
pub fn switch_to<W>(current: Option<Current>, others: impl IntoIterator<Item = (W, u64)>) -> Option<W> {
    let (window, size) = others.into_iter().max_by_key(|&(_, size)| size)?;
    match current {
        Some(current) if current.there && size <= current.area => None,
        _ => Some(window),
    }
}

/// How long a Recording goes on once its Game window is gone.
pub const GONE_LIMIT: Duration = Duration::from_secs(120);
/// A window that just went may be the Game exiting: nothing is written for this long, so that the footage
/// of a Game that exits doesn't end with a still picture. What was held back is written if the Game stays.
const SETTLE: Duration = Duration::from_millis(1500);

/// What a Recording does with the time.
#[derive(Debug, PartialEq)]
pub enum Picture {
    /// The window is there.
    Shown,
    /// Just gone: wait before writing on.
    Settling,
    /// Gone: the last frame is held.
    Held,
    /// Gone too long: the Recording ends.
    Over,
}

/// Whether the Game window of a Recording is there.
#[derive(Default)]
pub struct Presence {
    lost: Option<Instant>,
}

impl Presence {
    /// The window is gone. True if it was there.
    pub fn lost(&mut self, now: Instant) -> bool {
        let was = self.lost.is_none();
        self.lost.get_or_insert(now);
        was
    }

    /// The window is there. True if it was gone.
    pub fn found(&mut self) -> bool {
        self.lost.take().is_some()
    }

    pub fn at(&self, now: Instant) -> Picture {
        match self.lost.map(|lost| now.saturating_duration_since(lost)) {
            None => Picture::Shown,
            Some(gone) if gone < SETTLE => Picture::Settling,
            Some(gone) if gone < GONE_LIMIT => Picture::Held,
            Some(_) => Picture::Over,
        }
    }
}

/// How long a Game may run without a picture to record before Nightcap says so.
const CANT_CAPTURE_AFTER: Duration = Duration::from_secs(30);
/// The same for a Game that no window is seen of, though windows can be seen: it may have one that can't
/// (a native Wayland window), or still be loading.
const NO_WINDOW_AFTER: Duration = Duration::from_secs(120);

/// Watches a Game that isn't being recorded yet.
pub struct Watch {
    since: Instant,
    window: Option<Instant>,
}

impl Watch {
    pub fn new(now: Instant) -> Watch {
        Watch { since: now, window: None }
    }

    /// Whether it is time to warn. `has_window`: whether the Game has a window, where that can be known.
    pub fn due(&mut self, now: Instant, has_window: Option<bool>) -> bool {
        if has_window == Some(true) {
            self.window.get_or_insert(now);
        }
        let (from, after) = match (self.window, has_window) {
            (Some(seen), _) => (seen, CANT_CAPTURE_AFTER),
            (None, Some(_)) => (self.since, NO_WINDOW_AFTER),
            (None, None) => (self.since, CANT_CAPTURE_AFTER),
        };
        now.saturating_duration_since(from) >= after
    }
}

/// The id of the warning that `appid` can't be captured.
pub fn cant_capture(appid: u32) -> String {
    format!("cant-capture:{appid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: u64 = 1920 * 1080;

    fn s(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    #[test]
    fn helper_windows_dont_qualify() {
        assert!(qualifies(320, 240) && qualifies(1920, 1080));
        assert!(!qualifies(6, 6) && !qualifies(319, 1080) && !qualifies(1920, 239));
    }

    #[test]
    fn the_largest_window_is_taken_when_there_is_none() {
        assert_eq!(switch_to(None, [("launcher", 100), ("game", HD)]), Some("game"));
        assert_eq!(switch_to::<()>(None, []), None);
    }

    #[test]
    fn only_a_larger_window_takes_over_from_one_that_is_there() {
        let current = Some(Current { area: HD, there: true });
        assert_eq!(switch_to(current, [("chat", HD / 2), ("twin", HD)]), None);
        assert_eq!(switch_to(current, [("game", 2 * HD)]), Some("game"));
    }

    #[test]
    fn any_window_takes_over_from_one_that_is_gone() {
        let current = Some(Current { area: HD, there: false });
        assert_eq!(switch_to(current, [("game", HD / 2)]), Some("game"));
    }

    #[test]
    fn a_gone_window_is_waited_for_two_minutes() {
        let t = Instant::now();
        let mut presence = Presence::default();
        assert_eq!(presence.at(t), Picture::Shown);
        assert!(presence.lost(t));
        assert_eq!(presence.at(t + s(0.5)), Picture::Settling);
        // told again, the time it went stays
        assert!(!presence.lost(t + s(60.0)));
        assert_eq!(presence.at(t + s(2.0)), Picture::Held);
        assert_eq!(presence.at(t + s(119.9)), Picture::Held);
        assert_eq!(presence.at(t + s(120.0)), Picture::Over);
    }

    #[test]
    fn a_window_that_came_back_starts_the_two_minutes_over() {
        let t = Instant::now();
        let mut presence = Presence::default();
        presence.lost(t);
        assert!(presence.found());
        assert_eq!(presence.at(t + s(200.0)), Picture::Shown);
        presence.lost(t + s(200.0));
        assert_eq!(presence.at(t + s(300.0)), Picture::Held);
    }

    #[test]
    fn without_knowing_of_windows_thirty_seconds_from_the_start() {
        let t = Instant::now();
        let mut watch = Watch::new(t);
        assert!(!watch.due(t + s(29.9), None));
        assert!(watch.due(t + s(30.0), None));
    }

    #[test]
    fn thirty_seconds_from_when_the_window_is_seen() {
        let t = Instant::now();
        let mut watch = Watch::new(t);
        assert!(!watch.due(t + s(40.0), Some(false)));
        assert!(!watch.due(t + s(50.0), Some(true)));
        // it stays seen
        assert!(!watch.due(t + s(79.0), Some(false)));
        assert!(watch.due(t + s(80.0), Some(false)));
    }

    #[test]
    fn a_game_with_no_window_to_be_seen_is_given_two_minutes() {
        let t = Instant::now();
        let mut watch = Watch::new(t);
        assert!(!watch.due(t + s(119.0), Some(false)));
        assert!(watch.due(t + s(120.0), Some(false)));
    }
}
