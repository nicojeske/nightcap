//! The Tracks as captured: PCM that arrives in pieces with the time it was played, laid onto the Recording's
//! timeline and mixed, the mic cleaned on the way if wanted. Also which app's sound belongs on which Track.
//! Platform-neutral.

use std::collections::{HashMap, VecDeque};

use anyhow::Result;

use crate::mic_cleaner::{Cleaner, DELAY, FRAME};
use crate::recording::writer::{SAMPLE_RATE, TRACKS};

/// A Track with a source of its own; the Mix is made of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Track {
    Game,
    Mic,
    Voice,
    Other,
}

impl Track {
    pub const ALL: [Track; TRACKS - 1] = [Track::Game, Track::Mic, Track::Voice, Track::Other];

    /// Its place among the writer's Tracks, where 0 is the Mix.
    fn index(self) -> usize {
        1 + self as usize
    }
}

/// The voice-chat apps recorded on the Voice Track unless the settings say otherwise.
pub const DEFAULT_VOICE_APPS: [&str; 3] = ["Discord", "TeamSpeak", "Mumble"];

/// Whether an app known by `names` (its names and program, or a Flatpak's app id) is one of the voice-chat
/// apps: any name, or an app id's last part, starts with an entry, whatever the case ("TeamSpeak" also is
/// "TeamSpeak3", "Discord" also `com.discordapp.Discord`).
pub fn is_voice_app<'a>(names: impl IntoIterator<Item = &'a str>, voice_apps: &[String]) -> bool {
    let apps: Vec<String> = voice_apps.iter().map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty()).collect();
    // TeamSpeak 3's program on Windows and Linux is ts3client_…
    let teamspeak = apps.iter().any(|a| a == "teamspeak");
    names.into_iter().any(|name| {
        let name = name.to_lowercase();
        let last = name.rsplit('.').next().unwrap_or(&name);
        apps.iter().any(|a| name.starts_with(a) || last.starts_with(a)) || teamspeak && name.starts_with("ts3client")
    })
}

/// The voice-chat apps among the programs playing now.
pub fn voice_apps_among(playing: &[String], voice_apps: &[String]) -> Vec<String> {
    playing.iter().filter(|p| is_voice_app([p.as_str()], voice_apps)).cloned().collect()
}

/// How far behind the video the workers take the Tracks, for the captured audio to arrive: 200 ms, and what the
/// cleaning reads the mic ahead of the other Tracks (up to 30 ms), so that it has the same 200 ms.
pub const AUDIO_LAG: u64 = SAMPLE_RATE as u64 / 5 + (DELAY + FRAME) as u64;

/// The largest sample the cleaning takes in.
const MOST_CLEANED: f32 = 16.0;

/// The four Tracks of one Recording and their Mix. A Track may have several sources (each with its own
/// timing), which are added up; a Track without any is silent. The Mic track is cleaned if wanted, after its
/// sources are added up and before the Mix is made.
pub struct Mixer {
    sources: HashMap<(Track, u32), Timeline>,
    taken: u64,
    /// None: the mic as delivered.
    cleaning: Option<Cleaning>,
}

/// The cleaning of the Mic track. It hands out what it got 20 ms later, which is made up for by taking the
/// mic that much further along the timeline than the other Tracks.
struct Cleaning {
    cleaner: Cleaner,
    /// How far the mic's sources are taken.
    taken: u64,
    /// The cleaner's output still to come that belongs to before the Recording's start.
    early: usize,
    /// Cleaned mono samples not handed out yet.
    ready: VecDeque<f32>,
}

impl Mixer {
    /// The Mixer of a new Recording; `clean_mic`: whether the Mic track is cleaned. If the cleaning can't start,
    /// the raw mic is recorded.
    pub fn new(clean_mic: bool) -> Self {
        if !clean_mic {
            log::info!("the mic is recorded as delivered");
            return Mixer::cleaning_with(None);
        }
        Mixer::cleaning_with(Some(Cleaner::new()))
    }

    fn cleaning_with(cleaner: Option<Result<Cleaner>>) -> Self {
        let cleaning = match cleaner {
            Some(Ok(cleaner)) => {
                log::info!("the mic is cleaned");
                Some(Cleaning { cleaner, taken: 0, early: DELAY, ready: VecDeque::new() })
            }
            Some(Err(e)) => {
                log::warn!("can't clean the mic, so it is recorded as delivered: {e:#}");
                None
            }
            None => None,
        };
        Mixer { sources: HashMap::new(), taken: 0, cleaning }
    }

    /// Adds a piece of `source`'s sound to its Track, as [`Timeline::push`] does.
    pub fn push(&mut self, track: Track, source: u32, at_us: i64, samples: &[f32]) {
        let taken = match &self.cleaning {
            Some(cleaning) if track == Track::Mic => cleaning.taken,
            _ => self.taken,
        };
        self.sources.entry((track, source)).or_insert_with(|| Timeline::starting_at(taken as i64)).push(at_us, samples);
    }

    /// The samples up to sample number `end` not handed out yet: the Mix, then the four Tracks in stream
    /// order.
    pub fn take_until(&mut self, end: u64) -> [Vec<f32>; TRACKS] {
        let count = end.saturating_sub(self.taken) as usize * 2;
        self.taken = self.taken.max(end);
        let mut out: [Vec<f32>; TRACKS] = std::array::from_fn(|_| vec![0.0; count]);
        for ((track, _), timeline) in &mut self.sources {
            if self.cleaning.is_some() && *track == Track::Mic {
                continue;
            }
            add(&mut out[track.index()], timeline.take_until(self.taken));
        }
        if let Some(cleaning) = &mut self.cleaning {
            cleaning.fill(&mut self.sources, count / 2);
            for (both, v) in out[Track::Mic.index()].chunks_mut(2).zip(cleaning.ready.drain(..count / 2)) {
                both.fill(v);
            }
        }
        let [mix, tracks @ ..] = &mut out;
        for track in tracks {
            add(mix, track.iter().copied());
        }
        out
    }
}

fn add(sum: &mut [f32], samples: impl IntoIterator<Item = f32>) {
    for (sum, v) in sum.iter_mut().zip(samples) {
        *sum += v;
    }
}

impl Cleaning {
    /// Cleans the mic's `sources` further until `count` samples are ready.
    fn fill(&mut self, sources: &mut HashMap<(Track, u32), Timeline>, count: usize) {
        while self.ready.len() < count {
            self.taken += FRAME as u64;
            let mut stereo = [0.0; FRAME * 2];
            for (_, timeline) in sources.iter_mut().filter(|((track, _), _)| *track == Track::Mic) {
                add(&mut stereo, timeline.take_until(self.taken));
            }
            // one bad sample would stay in the cleaning's state, and a huge one overflows its sums: bounded far
            // over full scale (+24 dB), so that a mic somewhat over it goes in as it is
            let sane = |v: f32| if v.is_finite() { v.clamp(-MOST_CLEANED, MOST_CLEANED) } else { 0.0 };
            let mono = std::array::from_fn(|i| (sane(stereo[2 * i]) + sane(stereo[2 * i + 1])) / 2.0);
            let clean = self.cleaner.process(&mono);
            let early = self.early.min(FRAME);
            self.early -= early;
            self.ready.extend(&clean[early..]);
        }
    }
}

/// How far a piece's time may be from where the last one ended before the timeline follows the time rather
/// than the sample count (a long gap, or a source clock that drifted that far): 100 ms.
const DRIFT: i64 = SAMPLE_RATE as i64 / 10;
/// How far the pieces' times may stay from where the sound is put before it is drawn towards them: 10 ms,
/// which is more than the times' jitter averages to.
const TOLERANCE: f64 = SAMPLE_RATE as f64 / 100.0;
/// Where the drawing stops: 1 ms.
const SETTLED: f64 = SAMPLE_RATE as f64 / 1000.0;
/// One sample in this many is added or taken out while drawing: 0.5 %, too little to hear.
const SLEW: i64 = 200;
/// The shortest hole between two pieces' times that counts as sound lost in between: 2 ms.
const LOSS: i64 = SAMPLE_RATE as i64 / 500;

/// The most a stamp may be off the sample count and still be jitter: 40 ms.
const UNSTEADY_US: i64 = 40_000;

/// Steadies the times of a capture whose stamps jitter by milliseconds (a WASAPI mic's do), for the
/// [`Timeline`] takes a late time as sound lost in between: a piece follows the last one by its length, drawn
/// slowly towards its stamp, unless the capture says sound is missing or the stamp is far off.
#[derive(Default)]
pub struct Steady {
    /// Where the next piece starts, going by the last one.
    next_us: Option<i64>,
}

impl Steady {
    /// The time of a piece of `length_us` stamped `stamp_us` (None: its stamp is broken); `gap`: the capture
    /// says sound before it was lost.
    pub fn time(&mut self, stamp_us: Option<i64>, length_us: i64, gap: bool) -> Option<i64> {
        let at = match (self.next_us, stamp_us) {
            (Some(next), Some(stamp)) if !gap && (stamp - next).abs() <= UNSTEADY_US => next + (stamp - next) / 100,
            (next, stamp) => stamp.or(next)?,
        };
        self.next_us = Some(at + length_us);
        Some(at)
    }
}

/// One source's samples on the Recording's timeline (interleaved stereo), silent where nothing arrived.
#[derive(Default)]
pub struct Timeline {
    /// The samples from `taken` on.
    pending: VecDeque<f32>,
    /// Samples handed out already.
    taken: i64,
    /// The last piece, if there was one.
    last: Option<Last>,
    /// How much later than they are put the pieces' times have been of late (samples, averaged over 1 s).
    off: f64,
    /// Whether the sound is being drawn towards the times.
    drawing: bool,
    /// Samples passed while drawing that have not had theirs added or taken out yet.
    slewed: i64,
}

struct Last {
    /// Where its time put it, and where it went.
    stamped: i64,
    at: i64,
    count: i64,
    /// How many samples it was put down as: `count`, give or take what drawing changed.
    length: i64,
    /// The silence left before it for what seemed lost.
    hole: i64,
}

impl Timeline {
    pub fn new() -> Self {
        Timeline::default()
    }

    /// A timeline for a source that shows up when `taken` samples were handed out already.
    fn starting_at(taken: i64) -> Self {
        Timeline { taken, ..Timeline::default() }
    }

    /// Adds a piece whose first sample was played `at_us` microseconds after the Recording's start (negative:
    /// before it).
    ///
    /// Pieces follow each other sample by sample, whatever their times' jitter. But where one's time is at
    /// least half a piece later than the last one's end says, a piece between them was lost, and its place
    /// stays silent: each capture cycle's sound arrives with the time of that cycle or not at all. Should the
    /// piece after it be on time again, only that one stamp was late: the silence is taken back.
    ///
    /// What the times say on average is followed all the same: once the sound is more than `TOLERANCE` off
    /// them (a source clock that drifts, times that went back after a stall), each piece is stretched or
    /// squeezed by a little until it is back.
    pub fn push(&mut self, at_us: i64, samples: &[f32]) {
        let stamped = at_us * i64::from(SAMPLE_RATE) / 1_000_000;
        let count = (samples.len() / 2) as i64;
        if let Some(last) = &mut self.last
            && stamped - last.stamped - last.count < -(last.hole / 2)
            && last.hole > 0
        {
            let (at, hole) = (last.at, std::mem::take(&mut last.hole));
            last.at -= hole;
            last.stamped -= hole;
            let length = last.length;
            self.move_back(at, length, hole);
        }
        let (at, hole) = match &self.last {
            Some(last) if (stamped - (last.at + last.length)).abs() <= DRIFT => {
                let hole = stamped - last.stamped - last.count;
                let lost = if hole > (last.count / 2).max(LOSS) { hole } else { 0 };
                (last.at + last.length + lost, lost)
            }
            _ => {
                (self.off, self.drawing) = (0.0, false);
                (stamped, 0)
            }
        };
        let length = count + self.draw(stamped - at, count);
        self.last = Some(Last { stamped, at, count, length, hole });
        let stretched;
        let samples = if length == count {
            samples
        } else {
            stretched = stretch(samples, length as usize);
            &stretched
        };
        let skip = (self.taken - at).clamp(0, length);
        if skip == length {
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

    /// How many samples to add to (negative: take from) a piece of `count` whose time is `late` samples
    /// later than the place it goes to.
    fn draw(&mut self, late: i64, count: i64) -> i64 {
        self.off += (late as f64 - self.off) * (count as f64 / f64::from(SAMPLE_RATE)).min(1.0);
        self.drawing = self.off.abs() > if self.drawing { SETTLED } else { TOLERANCE };
        if !self.drawing {
            return 0;
        }
        self.slewed += count;
        let by = (self.slewed / SLEW) * if self.off > 0.0 { 1 } else { -1 };
        self.slewed %= SLEW;
        // the end moves by that much, and with it what the next pieces' times are compared with
        self.off -= by as f64;
        by
    }

    /// Moves the `count` samples at `at` (those not handed out yet) `by` samples earlier.
    fn move_back(&mut self, at: i64, count: i64, by: i64) {
        for n in at..at + count {
            let from = (n - self.taken) * 2;
            for channel in 0..2 {
                let Ok(from) = usize::try_from(from + channel) else { continue };
                let Some(v) = self.pending.get_mut(from).map(std::mem::take) else { continue };
                if let Some(out) = from.checked_sub(by as usize * 2).and_then(|to| self.pending.get_mut(to)) {
                    *out = v;
                }
            }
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

/// `samples` (interleaved stereo) as `length` samples, the first and last where they were and the others
/// spread evenly between them.
fn stretch(samples: &[f32], length: usize) -> Vec<f32> {
    let last = (samples.len() / 2).saturating_sub(1);
    let step = last as f64 / length.saturating_sub(1).max(1) as f64;
    (0..length)
        .flat_map(|n| {
            let at = n as f64 * step;
            let (from, share) = (at as usize, at.fract() as f32);
            let (from, to) = (from.min(last) * 2, (from + 1).min(last) * 2);
            [0, 1].map(|c| samples[from + c] + (samples[to + c] - samples[from + c]) * share)
        })
        .collect()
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
        // stamped 2 ms late and then 2 ms early: still contiguous
        t.push(at(12), &block(480, 0.2));
        t.push(at(18), &block(480, 0.3));
        let out = t.take_until(1440);
        assert_eq!(out[480 * 2], 0.2);
        assert_eq!(out[960 * 2], 0.3);
        assert_eq!(out[1439 * 2], 0.3);
    }

    #[test]
    fn a_lost_piece_leaves_silence_where_it_was() {
        let mut t = Timeline::new();
        t.push(at(0), &block(480, 0.1));
        // the 10 ms from 10 ms on never arrived: what follows must not move up into their place
        t.push(at(20), &block(480, 0.2));
        t.push(at(30), &block(480, 0.3));
        let out = t.take_until(1920);
        assert!(out[480 * 2..960 * 2].iter().all(|&v| v == 0.0));
        assert_eq!(out[960 * 2], 0.2);
        assert_eq!(out[1440 * 2], 0.3);
    }

    #[test]
    fn a_source_clock_that_drifts_stays_contiguous() {
        let mut t = Timeline::new();
        // every piece stamped 0.1 ms further off than the last: no single step is a loss
        for i in 0..100 {
            t.push(i * 10_100, &block(480, 0.5));
        }
        assert!(t.take_until(48_000).iter().all(|&v| v == 0.5));
    }

    #[test]
    fn jittering_stamps_put_no_hole_into_the_sound() {
        let (mut steady, mut t) = (Steady::default(), Timeline::new());
        // as a mic's: now and then a stamp is several ms late, and the next on time again
        for i in 0..100 {
            let late = if i % 7 == 3 { 9_000 } else { 0 };
            let at = steady.time(Some(i * 10_000 + late), 10_000, false).unwrap();
            t.push(at, &block(480, 0.5));
        }
        assert!(t.take_until(48_000).iter().all(|&v| v == 0.5));
    }

    #[test]
    fn one_stamp_late_by_more_than_half_a_piece_shifts_nothing() {
        let mut t = Timeline::new();
        for (i, late) in [0, 6_000, 0, 0].into_iter().enumerate() {
            t.push(i as i64 * 10_000 + late, &block(480, i as f32 + 1.0));
        }
        let out = t.take_until(1920);
        for i in 0..4 {
            assert!(out[i * 960..(i + 1) * 960].iter().all(|&v| v == i as f32 + 1.0), "piece {i}");
        }
    }

    #[test]
    fn a_reported_or_long_gap_keeps_its_place() {
        let mut steady = Steady::default();
        steady.time(Some(0), 10_000, false);
        assert_eq!(steady.time(Some(30_000), 10_000, true), Some(30_000));
        assert_eq!(steady.time(Some(500_000), 10_000, false), Some(500_000));
    }

    #[test]
    fn steadied_times_follow_a_drifting_stamp_clock() {
        let mut steady = Steady::default();
        // the stamps run 0.1 % fast against the sample count
        let last = (0..10_000).map(|i| steady.time(Some(i * 10_010), 10_000, false).unwrap()).last().unwrap();
        assert!((last - 9_999 * 10_010).abs() < 2_000, "{last}");
    }

    #[test]
    fn a_broken_stamp_follows_the_last_piece() {
        let mut steady = Steady::default();
        assert_eq!(steady.time(None, 10_000, false), None);
        steady.time(Some(5_000), 10_000, false);
        assert_eq!(steady.time(None, 10_000, false), Some(15_000));
    }

    /// Feeds `t` `pieces` pieces of `count` samples of a 500 Hz tone, the n-th stamped `stamp(n)` samples after the
    /// start, and returns how many samples before its stamp the last one was put.
    fn run(t: &mut Timeline, count: i64, pieces: i64, stamp: impl Fn(i64) -> i64) -> i64 {
        for n in 0..pieces {
            let tone: Vec<f32> = (n * count..(n + 1) * count)
                .flat_map(|i| [((i % 96) as f32 * std::f32::consts::TAU / 96.0).sin(); 2])
                .collect();
            t.push((stamp(n) * 1_000_000 + 47_999) / 48_000, &tone);
        }
        let last = t.last.as_ref().unwrap();
        last.stamped - last.at
    }

    /// The largest step between two neighbouring samples of the left channel.
    fn steepest(samples: &[f32]) -> f32 {
        samples.chunks(2).map(|c| c[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn times_that_went_back_after_a_gap_are_caught_up_with() {
        // as measured on a mic after PipeWire stalled: two pieces stamped 43 ms late, the rest on time again,
        // which left the sound 43 ms behind for the rest of the Recording
        let stamp = |n: i64| n * 2048 + if n == 10 || n == 11 { 2048 } else { 0 };
        for (seconds, within) in [(1, 2100), (15, 480)] {
            let mut t = Timeline::new();
            let early = run(&mut t, 2048, seconds * 48_000 / 2048 + 12, stamp);
            assert!(early.abs() <= within, "{early} after {seconds} s");
        }
    }

    #[test]
    fn drawing_the_sound_back_makes_no_click_and_no_hole() {
        // the stamps jump 43 ms back (and later, forth) for good: less than DRIFT
        for by in [-2064, 2064] {
            let mut t = Timeline::new();
            let early = run(&mut t, 480, 2000, |n| 4800 + n * 480 + if n >= 100 { by } else { 0 });
            assert!(early.abs() <= 480, "{early}");
            let out = t.take_until(2000 * 480);
            let sound = &out[9600..out.len() - 9600];
            // where the stamps jump forth, the silence for what seemed lost is as before
            let steps = if by < 0 { sound } else { &sound[200 * 960..] };
            assert!(steepest(steps) < 0.07, "{}", steepest(steps));
            assert!(steps.chunks(960).all(|piece| piece.iter().any(|&v| v.abs() > 0.5)));
        }
    }

    #[test]
    fn a_drifting_source_clock_does_not_leave_the_sound_behind() {
        // 200 ppm either way for 10 minutes: 120 ms, more than DRIFT, without ever jumping
        for ppm in [-200, 200] {
            let mut t = Timeline::new();
            let early = run(&mut t, 480, 60_000, |n| n * 480 + n * 480 * ppm / 1_000_000);
            assert!(early.abs() <= 530, "{early} at {ppm} ppm");
        }
    }

    #[test]
    fn jitter_changes_no_sample() {
        // every stamp a few ms off, now and then 9 ms late, as Windows' are
        let jitter = |n: i64| [0, 100, -50, 432, 50, -60, 80][(n % 7) as usize];
        let mut jittery = Timeline::new();
        run(&mut jittery, 480, 1000, |n| 480 + n * 480 + jitter(n));
        let mut steady = Timeline::new();
        run(&mut steady, 480, 1000, |n| 480 + n * 480);
        assert!(jittery.take_until(480_000) == steady.take_until(480_000));
    }

    #[test]
    fn a_mics_jittery_and_drifting_stamps_are_steadied_and_followed() {
        let (mut steady, mut t) = (Steady::default(), Timeline::new());
        // 10 minutes: 100 ppm fast, every seventh stamp 9 ms late
        let mut early = 0;
        for n in 0..60_000 {
            let stamp = n * 10_001 + if n % 7 == 3 { 9_000 } else { 0 };
            let at = steady.time(Some(stamp), 10_000, false).unwrap();
            t.push(at, &block(480, 0.5));
            early = n * 10_001 * 48 / 1000 - t.last.as_ref().unwrap().at;
        }
        assert!(early.abs() <= 720, "{early}");
        assert!(t.take_until(60_000 * 480).iter().all(|&v| v == 0.5));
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

    #[test]
    fn each_track_is_its_own_source_and_the_mix_holds_all_four() {
        let mut m = Mixer::new(false);
        for (track, v) in Track::ALL.into_iter().zip([0.1, 0.02, 0.003, 0.0004]) {
            m.push(track, 0, at(0), &block(480, v));
        }
        let [mix, game, mic, voice, other] = m.take_until(480);
        assert_eq!((game[0], mic[0], voice[0], other[0]), (0.1, 0.02, 0.003, 0.0004));
        assert!((mix[0] - 0.1234).abs() < 1e-6, "{}", mix[0]);
        assert_eq!(mix.len(), 960);
    }

    #[test]
    fn a_track_without_a_source_is_silent() {
        let mut m = Mixer::new(false);
        m.push(Track::Game, 0, at(0), &block(480, 0.5));
        let [_, _, mic, voice, other] = m.take_until(480);
        assert!(mic.iter().chain(&voice).chain(&other).all(|&v| v == 0.0));
        assert_eq!(other.len(), 960);
    }

    #[test]
    fn a_tracks_sources_are_added_up() {
        let mut m = Mixer::new(false);
        m.push(Track::Voice, 1, at(0), &block(480, 0.25));
        m.push(Track::Voice, 2, at(0), &block(480, 0.125));
        let [mix, _, _, voice, _] = m.take_until(480);
        assert_eq!((voice[0], mix[0]), (0.375, 0.375));
    }

    #[test]
    fn a_source_that_appears_later_lands_where_its_time_says() {
        let mut m = Mixer::new(false);
        m.take_until(48_000);
        m.push(Track::Voice, 0, at(1010), &block(480, 0.5));
        let [_, _, _, voice, _] = m.take_until(48_960);
        assert!(voice[..960].iter().all(|&v| v == 0.0));
        assert!(voice[960..].iter().all(|&v| v == 0.5));
    }

    #[test]
    fn a_cleaning_that_cant_start_leaves_the_mic_as_delivered() {
        let mut m = Mixer::cleaning_with(Some(Err(anyhow::anyhow!("no"))));
        let mic: Vec<f32> = (0..960).map(|i| i as f32 / 1000.0).collect();
        m.push(Track::Mic, 0, at(0), &mic);
        assert_eq!(m.take_until(480)[2], mic);
    }

    #[test]
    fn the_voice_apps_found_are_the_playing_ones_that_match() {
        let playing = ["Firefox", "Discord", "TeamSpeak3"].map(String::from);
        let apps = ["discord", "TeamSpeak", "Mumble"].map(String::from);
        assert_eq!(voice_apps_among(&playing, &apps), ["Discord", "TeamSpeak3"]);
    }

    #[test]
    fn voice_apps_are_known_by_name_program_or_flatpak_id() {
        let apps: Vec<String> = DEFAULT_VOICE_APPS.iter().map(|a| a.to_string()).collect();
        for names in [
            vec!["WEBRTC VoiceEngine", "Discord"],
            vec!["TeamSpeak3"],
            vec!["ts3client_win64"],
            vec!["mumble"],
            vec!["com.discordapp.Discord"],
        ] {
            assert!(is_voice_app(names.iter().copied(), &apps), "{names:?}");
        }
        assert!(!is_voice_app(["Firefox", "firefox", "org.mozilla.firefox"], &apps));
        assert!(!is_voice_app(["Discord"], &[String::new()]));
    }
}
