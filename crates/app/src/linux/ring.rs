//! The worker's side of the layer's ring of shared images: which slots it may ask a frame into, and which
//! arrived frame a video frame shows. A slot is the layer's from the request until the worker has taken the
//! frame out of it, so the layer never writes an image being read.

use std::collections::VecDeque;

use super::protocol::SLOTS;

pub struct Ring<F> {
    /// Asked for, or arrived and not taken yet.
    busy: [bool; SLOTS],
    /// Arrived frames, oldest first: the slot, when the Game presented it, and what to wait on.
    arrived: VecDeque<(usize, i64, F)>,
}

impl<F> Ring<F> {
    pub fn new() -> Ring<F> {
        Ring { busy: [false; SLOTS], arrived: VecDeque::new() }
    }

    /// A slot to ask the next frame into, if one is free.
    pub fn ask(&mut self) -> Option<usize> {
        let slot = self.busy.iter().position(|&busy| !busy)?;
        self.busy[slot] = true;
        Some(slot)
    }

    /// The frame asked into `slot` is there.
    pub fn arrived(&mut self, slot: usize, presented_us: i64, frame: F) {
        if slot < SLOTS {
            self.busy[slot] = true;
            self.arrived.push_back((slot, presented_us, frame));
        }
    }

    /// The newest frame presented before `time_us`. Its slot and those of the frames it supersedes are free
    /// again: take it before the next `ask`. One presented at `time_us` itself answers the request for that
    /// time and belongs to the next video frame, like those presented just after it: taken now, it would
    /// supersede this video frame's own and leave the next one nothing new.
    pub fn newest_before(&mut self, time_us: i64) -> Option<(usize, F)> {
        let mut newest = None;
        while self.arrived.front().is_some_and(|a| a.1 < time_us) {
            let (slot, _, frame) = self.arrived.pop_front()?;
            self.busy[slot] = false;
            newest = Some((slot, frame));
        }
        newest
    }

    /// Forgets the arrived frames: their slots are free again.
    pub fn discard_arrived(&mut self) {
        for (slot, ..) in self.arrived.drain(..) {
            self.busy[slot] = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_asked() -> Ring<char> {
        let mut ring = Ring::new();
        while ring.ask().is_some() {}
        ring
    }

    #[test]
    fn every_slot_is_asked_for_once() {
        let mut ring = Ring::<char>::new();
        let mut asked: Vec<usize> = std::iter::from_fn(|| ring.ask()).collect();
        asked.sort_unstable();
        assert_eq!(asked, (0..SLOTS).collect::<Vec<_>>());
    }

    #[test]
    fn frames_that_queued_up_go_to_the_video_frames_they_were_presented_for() {
        let mut ring = all_asked();
        ring.arrived(0, 10, 'a');
        ring.arrived(1, 27, 'b');
        ring.arrived(2, 44, 'c');
        assert_eq!(ring.newest_before(17), Some((0, 'a')));
        assert_eq!(ring.newest_before(33), Some((1, 'b')));
        assert_eq!(ring.newest_before(50), Some((2, 'c')));
        assert_eq!(ring.newest_before(67), None);
    }

    #[test]
    fn a_frame_presented_exactly_at_a_tick_is_the_next_video_frames() {
        let mut ring = all_asked();
        ring.arrived(0, 10, 'a');
        ring.arrived(1, 17, 'b');
        assert_eq!(ring.newest_before(17), Some((0, 'a')));
        assert_eq!(ring.newest_before(33), Some((1, 'b')));
    }

    #[test]
    fn a_superseded_frame_frees_its_slot() {
        let mut ring = all_asked();
        ring.arrived(3, 10, 'a');
        ring.arrived(5, 12, 'b');
        assert_eq!(ring.ask(), None, "an arrived frame still holds its slot");
        assert_eq!(ring.newest_before(17), Some((5, 'b')));
        let mut free = [ring.ask(), ring.ask(), ring.ask()];
        free.sort_unstable();
        assert_eq!(free, [None, Some(3), Some(5)]);
    }

    #[test]
    fn a_frame_presented_later_stays() {
        let mut ring = all_asked();
        ring.arrived(0, 20, 'a');
        assert_eq!(ring.newest_before(17), None);
        assert_eq!(ring.ask(), None);
    }

    #[test]
    fn discarding_frees_the_arrived_slots_only() {
        let mut ring = all_asked();
        ring.arrived(4, 20, 'a');
        ring.discard_arrived();
        assert_eq!(ring.newest_before(100), None);
        assert_eq!((ring.ask(), ring.ask()), (Some(4), None));
    }
}
