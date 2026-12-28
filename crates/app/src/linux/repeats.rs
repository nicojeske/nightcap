//! Why video frames repeat: the Game window was gone, the Game presented nothing for them, or neither. Only
//! the last is Nightcap's doing. A frame is copied from the first present at or after the time its request
//! asks for, so one presented later says the Game presented nothing in between.

use std::collections::VecDeque;

use super::protocol::SLOTS;

#[derive(Default)]
pub struct Repeats {
    /// When each slot's outstanding request started to apply.
    asked: [Option<i64>; SLOTS],
    /// The latest times the Game presented nothing in: from, until.
    quiet: VecDeque<(i64, i64)>,
    /// Repeats not explained (yet): the tick before and the tick repeated.
    unexplained: Vec<(i64, i64)>,
    gone: u64,
    idle: u64,
}

/// What the repeats of a Recording come to.
#[derive(Debug, PartialEq)]
pub struct Counts {
    /// With the Game window gone.
    pub gone: u64,
    /// While the Game presented nothing.
    pub idle: u64,
    /// Though the Game presented: what Nightcap missed.
    pub missed: u64,
}

impl Repeats {
    /// A frame presented at or after `at_us` was asked into `slot` at `now_us`.
    pub fn asked(&mut self, slot: usize, at_us: i64, now_us: i64) {
        if let Some(asked) = self.asked.get_mut(slot) {
            *asked = Some(at_us.max(now_us));
        }
    }

    /// The frame asked into `slot` was presented at `presented_us`.
    pub fn arrived(&mut self, slot: usize, presented_us: i64) {
        if let Some(since) = self.asked.get_mut(slot).and_then(Option::take) {
            self.quiet_for(since, presented_us);
        }
    }

    /// The video frame of `tick_us` repeats the one of `before_us`; `gone` if the window isn't there.
    pub fn repeated(&mut self, before_us: i64, tick_us: i64, gone: bool) {
        if gone {
            self.gone += 1;
        } else if self.quiet.iter().any(|&q| covers(q, before_us, tick_us)) {
            self.idle += 1;
        } else {
            self.unexplained.push((before_us, tick_us));
        }
    }

    /// Nothing of the outstanding requests had arrived by `now_us`: the Game presented nothing since.
    pub fn nothing_by(&mut self, now_us: i64) {
        if let Some(since) = self.asked.iter().flatten().min() {
            self.quiet_for(*since, now_us);
        }
    }

    /// The counts so far, which start over.
    pub fn take(&mut self) -> Counts {
        let missed = std::mem::take(&mut self.unexplained).len() as u64;
        Counts { gone: std::mem::take(&mut self.gone), idle: std::mem::take(&mut self.idle), missed }
    }

    fn quiet_for(&mut self, from: i64, until: i64) {
        if until <= from {
            return;
        }
        let before = self.unexplained.len();
        self.unexplained.retain(|&(before_us, tick_us)| !covers((from, until), before_us, tick_us));
        self.idle += (before - self.unexplained.len()) as u64;
        // a video frame still to be encoded may be explained by it too; older ones than the ring can't
        self.quiet.push_back((from, until));
        if self.quiet.len() > 4 * SLOTS {
            self.quiet.pop_front();
        }
    }
}

/// Whether a time the Game presented nothing in covers all of the video frame's.
fn covers((from, until): (i64, i64), before_us: i64, tick_us: i64) -> bool {
    from <= before_us && tick_us < until
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(gone: u64, idle: u64, missed: u64) -> Counts {
        Counts { gone, idle, missed }
    }

    #[test]
    fn a_frame_presented_late_says_the_game_presented_nothing_until_then() {
        let mut r = Repeats::default();
        r.asked(0, 100, 0);
        r.repeated(100, 117, false);
        r.repeated(117, 133, false);
        r.arrived(0, 140);
        assert_eq!(r.take(), counts(0, 2, 0));
    }

    #[test]
    fn the_frame_may_arrive_before_the_video_frames_it_explains() {
        let mut r = Repeats::default();
        r.asked(0, 100, 0);
        r.arrived(0, 140);
        r.repeated(100, 117, false);
        assert_eq!(r.take(), counts(0, 1, 0));
    }

    #[test]
    fn a_repeat_though_the_game_presented_is_missed() {
        let mut r = Repeats::default();
        r.asked(0, 100, 0);
        r.arrived(0, 102);
        r.repeated(100, 117, false);
        assert_eq!(r.take(), counts(0, 0, 1));
    }

    #[test]
    fn a_request_sent_late_says_nothing_about_the_time_before() {
        let mut r = Repeats::default();
        r.asked(0, 100, 130);
        r.arrived(0, 132);
        r.repeated(100, 117, false);
        assert_eq!(r.take(), counts(0, 0, 1));
    }

    #[test]
    fn a_request_still_waiting_explains_what_is_past() {
        let mut r = Repeats::default();
        r.asked(0, 100, 0);
        r.asked(1, 117, 0);
        r.repeated(100, 117, false);
        r.repeated(183, 200, false);
        r.nothing_by(150);
        assert_eq!(r.take(), counts(0, 1, 1));
    }

    #[test]
    fn a_window_gone_comes_first_and_the_counts_start_over() {
        let mut r = Repeats::default();
        r.repeated(100, 117, true);
        assert_eq!(r.take(), counts(1, 0, 0));
        assert_eq!(r.take(), counts(0, 0, 0));
    }
}
