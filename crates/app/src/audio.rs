//! The Tracks as captured: PCM that arrives in pieces with the time it was played, laid onto the Recording's
//! timeline. Platform-neutral.

use std::collections::VecDeque;

use crate::recording::writer::SAMPLE_RATE;

/// How far a piece's time may be from where the last one ended before it counts as a gap (or an overlap)
/// rather than capture jitter: 100 ms.
const JITTER: i64 = SAMPLE_RATE as i64 / 10;

/// One source's samples on the Recording's timeline (interleaved stereo), silent where nothing arrived.
#[derive(Default)]
pub struct Timeline {
    /// The samples from `taken` on.
    pending: VecDeque<f32>,
    /// Samples handed out already.
    taken: i64,
    /// Where the next piece goes if it is contiguous with the last.
    next: Option<i64>,
}

impl Timeline {
    pub fn new() -> Self {
        Timeline::default()
    }

    /// Adds a piece whose first sample was played `at_us` microseconds after the Recording's start (negative:
    /// before it).
    pub fn push(&mut self, at_us: i64, samples: &[f32]) {
        let stamped = at_us * i64::from(SAMPLE_RATE) / 1_000_000;
        let at = match self.next {
            Some(next) if (stamped - next).abs() <= JITTER => next,
            _ => stamped,
        };
        let count = (samples.len() / 2) as i64;
        self.next = Some(at + count);
        let skip = (self.taken - at).clamp(0, count);
        if skip == count {
            return;
        }
        let offset = (at + skip - self.taken) as usize * 2;
        let samples = &samples[skip as usize * 2..];
        if self.pending.len() < offset + samples.len() {
            self.pending.resize(offset + samples.len(), 0.0);
        }
        for (out, &v) in self.pending.iter_mut().skip(offset).zip(samples) {
            *out = v;
        }
    }

    /// The samples up to sample number `end` not handed out yet; silence where nothing has arrived.
    pub fn take_until(&mut self, end: u64) -> Vec<f32> {
        let count = (end as i64 - self.taken).max(0) as usize * 2;
        self.taken = self.taken.max(end as i64);
        let mut out: Vec<f32> = self.pending.drain(..count.min(self.pending.len())).collect();
        out.resize(count, 0.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` stereo samples of value `v`.
    fn block(n: usize, v: f32) -> Vec<f32> {
        vec![v; n * 2]
    }

    fn at(ms: i64) -> i64 {
        ms * 1000
    }

    #[test]
    fn audio_from_before_the_first_frame_is_dropped() {
        let mut t = Timeline::new();
        // 100 ms of audio whose first sample was played 40 ms before the Recording started
        t.push(-at(40), &block(4800, 0.5));
        let out = t.take_until(4800);
        assert_eq!(out.len(), 9600);
        assert!(out[..2880 * 2].iter().all(|&v| v == 0.5));
        assert!(out[2880 * 2..].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn audio_that_arrives_after_its_time_was_handed_out_is_dropped() {
        let mut t = Timeline::new();
        t.take_until(48_000);
        t.push(at(100), &block(480, 0.5)); // long gone
        assert!(t.take_until(48_480).iter().all(|&v| v == 0.0));
    }

    #[test]
    fn a_late_start_is_silence_until_then() {
        let mut t = Timeline::new();
        t.push(at(10), &block(480, 0.25));
        let out = t.take_until(960);
        assert!(out[..960].iter().all(|&v| v == 0.0));
        assert!(out[960..].iter().all(|&v| v == 0.25));
    }

    #[test]
    fn pieces_follow_each_other_despite_jitter() {
        let mut t = Timeline::new();
        t.push(at(0), &block(480, 0.1));
        // stamped 5 ms late and then 5 ms early: still contiguous
        t.push(at(15), &block(480, 0.2));
        t.push(at(15), &block(480, 0.3));
        let out = t.take_until(1440);
        assert_eq!(out[480 * 2], 0.2);
        assert_eq!(out[960 * 2], 0.3);
        assert_eq!(out[1439 * 2], 0.3);
    }

    #[test]
    fn a_real_gap_in_the_capture_stays_a_gap() {
        let mut t = Timeline::new();
        t.push(at(0), &block(480, 0.1));
        // nothing arrived for half a second
        t.push(at(500), &block(480, 0.2));
        let out = t.take_until(24480);
        assert_eq!(out[470 * 2], 0.1);
        assert_eq!(out[1000 * 2], 0.0);
        assert_eq!(out[24000 * 2], 0.2);
    }

    #[test]
    fn taking_continues_where_it_stopped() {
        let mut t = Timeline::new();
        t.push(at(0), &block(100, 0.1));
        assert_eq!(t.take_until(50).len(), 100);
        t.push(at(2), &block(100, 0.2));
        let out = t.take_until(200);
        assert_eq!(out.len(), 300);
        assert_eq!(out[0], 0.1);
        assert_eq!(out[100 * 2], 0.2);
    }

    #[test]
    fn audio_for_what_was_already_taken_is_dropped() {
        let mut t = Timeline::new();
        t.take_until(480);
        t.push(at(0), &block(960, 0.1));
        let out = t.take_until(960);
        assert!(out.iter().all(|&v| v == 0.1));
        assert_eq!(out.len(), 960);
    }
}
