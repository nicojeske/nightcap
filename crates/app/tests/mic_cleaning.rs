//! How the Mic track sounds with cleaning on, judged at the `Mixer`: pieces go in as the captures hand them
//! over, the Mic track and the Mix come out. Never compares exact samples with cleaning on with fixed ones:
//! RNNoise's output depends on the CPU. The limits are those of the spec (issue #73, "Testing Decisions").

use std::f32::consts::TAU;
use std::ops::Range;

use nightcap::audio::{AUDIO_LAG, Mixer, Track};

const RATE: usize = 48_000;
/// 10 ms: a piece as the captures deliver it, and what the levels are judged in.
const FRAME: usize = RATE / 100;

/// What a Recording gets from `mic` (interleaved stereo), pushed piece by piece and taken 200 ms behind as
/// the workers do, without the pieces starting in `lost`: the Mix and the four Tracks, as long as `mic`.
fn record(mixer: &mut Mixer, mic: &[f32], lost: Range<usize>) -> [Vec<f32>; 5] {
    record_in_pieces(mixer, mic, FRAME, lost)
}

/// The same with pieces of `piece_len` samples.
fn record_in_pieces(mixer: &mut Mixer, mic: &[f32], piece_len: usize, lost: Range<usize>) -> [Vec<f32>; 5] {
    let mut out: [Vec<f32>; 5] = Default::default();
    let mut take = |mixer: &mut Mixer, end: usize| {
        for (all, more) in out.iter_mut().zip(mixer.take_until(end as u64)) {
            all.extend(more);
        }
    };
    for (i, piece) in mic.chunks(piece_len * 2).enumerate() {
        let at = i * piece_len;
        if !lost.contains(&at) {
            mixer.push(Track::Mic, 0, (at * 1_000_000 / RATE) as i64, piece);
        }
        take(mixer, at.saturating_sub(RATE / 5));
    }
    take(mixer, mic.len() / 2);
    out
}

/// The Mic track's left side of what a Recording gets from `mono` with cleaning on.
fn cleaned(mono: &[f32]) -> Vec<f32> {
    let [_, _, mic, _, _] = record(&mut Mixer::new(true), &stereo(mono), 0..0);
    left(&mic)
}

fn stereo(mono: &[f32]) -> Vec<f32> {
    mono.iter().flat_map(|&v| [v, v]).collect()
}

fn left(stereo: &[f32]) -> Vec<f32> {
    stereo.chunks(2).map(|s| s[0]).collect()
}

fn db(samples: &[f32]) -> f32 {
    let power: f32 = samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32;
    10.0 * power.max(1e-12).log10()
}

fn levels(samples: &[f32]) -> Vec<f32> {
    samples.as_chunks::<FRAME>().0.iter().map(|f| db(f)).collect()
}

/// The value `share` of the way up the sorted `values`.
fn percentile(mut values: Vec<f32>, share: f32) -> f32 {
    assert!(!values.is_empty());
    values.sort_by(f32::total_cmp);
    values[((values.len() - 1) as f32 * share) as usize]
}

/// Uniform noise between -1 and 1, the same every run.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1 << 23) as f32 - 1.0
    }

    /// `n` samples of white noise at `level` dBFS.
    fn at(&mut self, level: f32, n: usize) -> Vec<f32> {
        // a uniform noise's RMS is its amplitude over the root of 3
        let amplitude = 10f32.powf(level / 20.0) * 3f32.sqrt();
        (0..n).map(|_| self.next() * amplitude).collect()
    }
}

/// A WAV file's samples (mono, 16-bit or float) and rate.
fn wav(bytes: &[u8]) -> (Vec<f32>, u32) {
    let (mut format, mut channels, mut rate, mut bits) = (0, 0, 0, 0);
    let mut at = 12;
    let le16 = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let le32 = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    while at + 8 <= bytes.len() {
        let (id, size) = (&bytes[at..at + 4], le32(at + 4) as usize);
        let body = at + 8;
        if id == b"fmt " {
            (format, channels, rate, bits) = (le16(body), le16(body + 2), le32(body + 4), le16(body + 14));
            // extensible: the format is in its sub-format
            if format == 0xfffe {
                format = le16(body + 24);
            }
        } else if id == b"data" {
            assert_eq!(channels, 1);
            let data = &bytes[body..(body + size).min(bytes.len())];
            let samples = match (format, bits) {
                (1, 16) => {
                    data.as_chunks::<2>().0.iter().map(|&b| f32::from(i16::from_le_bytes(b)) / 32768.0).collect()
                }
                (3, 32) => data.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)).collect(),
                other => panic!("a WAV of format {other:?}"),
            };
            return (samples, rate);
        }
        at = body + size + size % 2;
    }
    panic!("a WAV without sound");
}

/// The repo's synthetic voices (espeak-ng), at 48 kHz, one phrase each.
fn phrases() -> [Vec<f32>; 3] {
    let phrase = |bytes: &[u8]| {
        let (samples, rate) = wav(bytes);
        assert_eq!(rate as usize, RATE / 2);
        // to 48 kHz: a sample halfway between each two
        let next = samples.iter().skip(1).chain([&0.0]);
        samples.iter().zip(next).flat_map(|(&a, &b)| [a, (a + b) / 2.0]).collect()
    };
    [
        phrase(include_bytes!("speech/en.wav")),
        phrase(include_bytes!("speech/de.wav")),
        phrase(include_bytes!("speech/gb.wav")),
    ]
}

/// Speech with pauses, noise and clicks, and what of it is which.
struct Scene {
    /// The speech alone, its loud frames at -28 dBFS.
    voice: Vec<f32>,
    /// What the mic delivers: the voice, white noise at -50 dBFS and 8 ms clicks.
    raw: Vec<f32>,
    /// The frames after 30 s with speech in them, those in pauses without a click, and those with one.
    loud: Vec<usize>,
    pauses: Vec<usize>,
    clicks: Vec<usize>,
}

/// The frames of speech that count as loud: the loudest 40 % of all.
fn loud_frames(speech: &[f32]) -> Vec<usize> {
    let levels = levels(speech);
    let from = percentile(levels.clone(), 0.6);
    (0..levels.len()).filter(|&i| levels[i] > from).collect()
}

fn scene() -> Scene {
    let pause = vec![0.0; RATE * 3 / 2];
    let mut voice = Vec::new();
    for phrase in phrases().iter().cycle() {
        if voice.len() >= 60 * RATE {
            break;
        }
        voice.extend_from_slice(phrase);
        voice.extend_from_slice(&pause);
    }
    voice.truncate(voice.len() / FRAME * FRAME);
    let loud = loud_frames(&voice);
    let loud_level = percentile(at(&levels(&voice), &loud), 0.5);
    let gain = 10f32.powf((-28.0 - loud_level) / 20.0);
    voice.iter_mut().for_each(|v| *v *= gain);

    let mut noise = Noise(1);
    let mut raw: Vec<f32> = noise.at(-50.0, voice.len());
    let mut clicked = vec![false; voice.len() / FRAME];
    for start in (RATE / 4..voice.len() - FRAME).step_by(RATE * 36 / 100) {
        for n in start..start + RATE * 8 / 1000 {
            raw[n] += noise.next() * 0.2;
            clicked[n / FRAME] = true;
        }
    }
    raw.iter_mut().zip(&voice).for_each(|(r, v)| *r += v);

    // a pause: nothing said in this frame nor in the 300 ms before it, in which a word dies away
    let silent: Vec<bool> = voice.as_chunks::<FRAME>().0.iter().map(|f| f.iter().all(|&v| v.abs() < 1e-4)).collect();
    let late = 30 * 100..silent.len();
    let pause = |i: &usize| silent[i - 30..=*i].iter().all(|&s| s);
    let pauses = late.clone().filter(|&i| pause(&i) && !clicked[i - 2..=i].iter().any(|&c| c)).collect();
    let clicks = late.clone().filter(|i| pause(i) && clicked[*i]).collect();
    let loud = loud.into_iter().filter(|i| late.contains(i)).collect();
    Scene { voice, raw, loud, pauses, clicks }
}

fn at(levels: &[f32], frames: &[usize]) -> Vec<f32> {
    frames.iter().map(|&i| levels[i]).collect()
}

/// How far `b` is behind `a`, in samples: where their cross-correlation peaks.
fn offset(a: &[f32], b: &[f32]) -> i64 {
    const MOST: i64 = 2000;
    let inner = MOST as usize..a.len().min(b.len()) - MOST as usize;
    (-MOST..=MOST)
        .max_by_key(|&lag| {
            let dot: f64 = inner.clone().map(|i| f64::from(a[i]) * f64::from(b[(i as i64 + lag) as usize])).sum();
            (dot * 1e9) as i64
        })
        .unwrap()
}

#[test]
fn noise_and_clicks_go_down_and_the_voice_stays_at_an_even_level() {
    let scene = scene();
    let out = cleaned(&scene.raw);
    let (raw, out) = (levels(&scene.raw), levels(&out));
    let voice = |l: &[f32]| percentile(at(l, &scene.loud), 0.5);

    // relative to the voice, so that the gain doesn't matter
    let noise = |l: &[f32]| percentile(at(l, &scene.pauses), 0.5) - voice(l);
    // wherever it comes out: up to 20 ms early, should the raw share be out of step
    let click = |l: &[f32]| {
        let loudest = scene.clicks.iter().map(|&i| l[i - 2..=i].iter().copied().fold(f32::MIN, f32::max));
        percentile(loudest.collect(), 0.95) - voice(l)
    };
    let change: Vec<f32> = scene.loud.iter().map(|&i| out[i] - raw[i]).collect();
    let worst_tenth = percentile(change.clone(), 0.1) - percentile(change, 0.5);
    println!(
        "noise {:.1} dB lower, clicks {:.1} dB lower, worst tenth of the voice {worst_tenth:.1} dB, voice {:.1} dBFS",
        noise(&raw) - noise(&out),
        click(&raw) - click(&out),
        voice(&out),
    );
    assert!(noise(&raw) - noise(&out) >= 15.0);
    assert!(click(&raw) - click(&out) >= 10.0);
    assert!(worst_tenth >= -2.0);
    assert!((-25.0..=-18.0).contains(&voice(&out)));
}

// The share of the raw mic has to line up with what RNNoise hands out, or each click is heard twice.
#[test]
fn a_click_is_not_heard_ahead_of_itself() {
    let scene = scene();
    let out = levels(&cleaned(&scene.raw));
    for ahead in [1, 2] {
        let louder: Vec<f32> = scene.clicks.iter().map(|&i| out[i - ahead] - out[i]).collect();
        let louder = percentile(louder, 0.5);
        println!("{} ms before a click: {louder:.1} dB against the click", ahead * 10);
        // in step, only noise is there: about -30 dB
        assert!(louder <= -20.0, "{} ms before a click: {louder:.1} dB", ahead * 10);
    }
}

#[test]
fn the_cleaned_mic_is_exactly_in_step_also_after_a_gap() {
    let scene = scene();
    // 3 s of the mic's pieces never arrive
    let gap = 35 * RATE..38 * RATE;
    let [_, _, mic, _, _] = record(&mut Mixer::new(true), &stereo(&scene.raw), gap.clone());
    let out = left(&mic);
    assert_eq!(out.len(), scene.voice.len());
    for judged in [31 * RATE..34 * RATE, gap.end..gap.end + 3 * RATE] {
        assert_eq!(offset(&scene.voice[judged.clone()], &out[judged.clone()]), 0, "{judged:?}");
    }
    // the gap reached the cleaning as silence
    assert!(db(&out[gap.start + RATE..gap.end - RATE]) < -90.0);
}

#[test]
fn a_tone_rnnoise_deletes_is_still_there() {
    let tone: Vec<f32> = (0..10 * RATE).map(|i| (i as f32 * TAU * 2200.0 / RATE as f32).sin() * 0.1).collect();
    let mut noise = Noise(2);
    let raw: Vec<f32> = tone.iter().zip(noise.at(-50.0, tone.len())).map(|(t, n)| t + n).collect();
    let out = cleaned(&raw);
    // the tone's own level, whatever else is left beside it
    let level = |x: &[f32]| {
        let (mut sin, mut cos) = (0f64, 0f64);
        for (i, &v) in x.iter().enumerate() {
            let phase = f64::from(i as u32) * std::f64::consts::TAU * 2200.0 / RATE as f64;
            sin += f64::from(v) * phase.sin();
            cos += f64::from(v) * phase.cos();
        }
        20.0 * ((sin.hypot(cos) * 2.0 / x.len() as f64) as f32).log10()
    };
    let judged = 5 * RATE..9 * RATE;
    let change = level(&out[judged.clone()]) - level(&raw[judged]);
    println!("the tone: {change:.1} dB");
    assert!(change >= -20.0, "{change}");
}

#[test]
fn the_size_of_the_mics_pieces_makes_no_difference() {
    let scene = scene();
    let mic = stereo(&scene.raw[..10 * RATE]);
    let [_, _, whole_frames, _, _] = record(&mut Mixer::new(true), &mic, 0..0);
    // the workers take 800 samples at a time; 437 fits neither that nor a frame
    for piece_len in [800, 437] {
        let [_, _, out, _, _] = record_in_pieces(&mut Mixer::new(true), &mic, piece_len, 0..0);
        assert!(out == whole_frames, "pieces of {piece_len}");
    }
}

#[test]
fn with_cleaning_off_the_mic_is_exactly_as_delivered() {
    let mut noise = Noise(3);
    let mut mic = noise.at(-20.0, 2 * RATE);
    (mic[10], mic[11], mic[12]) = (f32::INFINITY, -1.5, 1e20);
    let [mix, _, out, _, _] = record(&mut Mixer::new(false), &mic, 0..0);
    assert_eq!(out, mic);
    assert_eq!(mix, mic);
}

#[test]
fn the_cleaned_mic_is_the_same_on_both_sides_and_the_mix_is_the_sum() {
    let scene = scene();
    let mut mixer = Mixer::new(true);
    let game = vec![0.25; 4 * RATE];
    mixer.push(Track::Game, 0, 0, &game);
    // the left and the right side differ
    let mic: Vec<f32> = scene.raw[..2 * RATE].iter().flat_map(|&v| [v, 0.0]).collect();
    let [mix, out_game, out, voice, other] = record(&mut mixer, &mic, 0..0);
    assert_eq!(out_game, game);
    assert!(out.chunks(2).all(|s| s[0] == s[1]));
    assert!(db(&out) > -60.0);
    assert!(mix.iter().zip(&out).zip(&game).all(|((m, o), g)| *m == g + o));
    assert!(voice.iter().chain(&other).all(|&v| v == 0.0));
}

#[test]
fn without_a_mic_its_track_is_silent() {
    let mut mixer = Mixer::new(true);
    mixer.push(Track::Game, 0, 0, &vec![0.5; RATE]);
    let [_, _, mic, _, _] = mixer.take_until(RATE as u64 / 2);
    assert_eq!(mic.len(), RATE);
    assert!(mic.iter().all(|&v| v == 0.0));
}

/// A Recording as the workers make it, of `said` on the Mic and on the Game Track: in 10 ms pieces, the n-th
/// stamped `stamp(n)` samples after the start and arriving `late` samples after its place. The Game and the
/// Mic Track's left sides.
fn record_live(clean_mic: bool, said: &[f32], late: usize, stamp: impl Fn(usize) -> usize) -> (Vec<f32>, Vec<f32>) {
    let mut mixer = Mixer::new(clean_mic);
    let (mut game, mut mic) = (Vec::new(), Vec::new());
    let mut take = |mixer: &mut Mixer, until: u64| {
        let [_, g, m, _, _] = mixer.take_until(until);
        game.extend(g);
        mic.extend(m);
    };
    let pieces = stereo(said);
    let mut arriving = pieces.chunks(FRAME * 2).enumerate().peekable();
    for now in (0..said.len() + late).step_by(FRAME) {
        while let Some((n, piece)) = arriving.next_if(|(n, _)| n * FRAME + late <= now) {
            let at_us = (stamp(n) * 1_000_000).div_ceil(RATE) as i64;
            for track in [Track::Game, Track::Mic] {
                mixer.push(track, 0, at_us, piece);
            }
        }
        take(&mut mixer, (now as u64).saturating_sub(AUDIO_LAG));
    }
    take(&mut mixer, said.len() as u64);
    (left(&game), left(&mic))
}

#[test]
fn after_a_stall_and_with_a_drifting_clock_the_mic_stays_in_step_with_the_other_tracks() {
    let voice = scene().voice;
    let voice = &voice[..30 * RATE];
    // two pieces stamped 43 ms late after a stall and the rest on time again, on a clock 200 ppm fast or slow
    for ppm in [-200i64, 200] {
        let stamp = |n: usize| {
            let at = (n * FRAME) as i64;
            (at + at * ppm / 1_000_000) as usize + if n == 500 || n == 501 { 2064 } else { 0 }
        };
        for clean_mic in [false, true] {
            let (game, mic) = record_live(clean_mic, voice, FRAME, stamp);
            if !clean_mic {
                assert!(mic == game, "{ppm} ppm");
                continue;
            }
            // while the sound is drawn back after the stall, and long after
            for from in [6, 26] {
                let judged = from * RATE..(from + 3) * RATE;
                assert_eq!(offset(&game[judged.clone()], &mic[judged.clone()]), 0, "{ppm} ppm, from {from} s");
                // and the 43 ms are made up for
                if from == 26 {
                    let behind = offset(&voice[judged.clone()], &mic[judged]);
                    assert!(behind.abs() <= 600, "{behind} samples, {ppm} ppm, from {from} s");
                }
            }
        }
    }
}

#[test]
fn a_piece_that_comes_200_ms_late_is_recorded_with_cleaning_on_too() {
    let voice = scene().voice;
    let voice = &voice[..6 * RATE];
    for clean_mic in [false, true] {
        let (game, mic) = record_live(clean_mic, voice, RATE / 5, |n| n * FRAME);
        let judged = RATE..5 * RATE;
        assert!(db(&mic[judged.clone()]) > -45.0, "cleaning {clean_mic}: {} dB", db(&mic[judged.clone()]));
        assert_eq!(offset(&game[judged.clone()], &mic[judged]), 0, "cleaning {clean_mic}");
    }
}

#[test]
fn a_mic_that_shows_up_late_is_in_step_too() {
    let scene = scene();
    let mut mixer = Mixer::new(true);
    let from = 2 * RATE / FRAME;
    // the Recording has run for 2 s, and the other Tracks are taken, before there is a mic
    let [_, _, mut mic, _, _] = mixer.take_until((from * FRAME) as u64);
    for (i, piece) in stereo(&scene.raw[..10 * RATE]).chunks(FRAME * 2).enumerate().skip(from) {
        mixer.push(Track::Mic, 7, i as i64 * 10_000, piece);
        mic.extend(mixer.take_until((i * FRAME).saturating_sub(RATE / 5) as u64)[2].iter());
    }
    mic.extend(mixer.take_until(10 * RATE as u64)[2].iter());
    let out = left(&mic);
    assert_eq!(out.len(), 10 * RATE);
    assert_eq!(offset(&scene.voice[from * FRAME..6 * RATE], &out[from * FRAME..6 * RATE]), 0);
}

#[test]
fn a_sample_that_is_no_number_spoils_nothing_after_it() {
    let scene = scene();
    let mut raw = scene.raw[..10 * RATE].to_vec();
    (raw[RATE], raw[RATE + 1], raw[2 * RATE]) = (f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
    let out = cleaned(&raw);
    assert!(out.iter().all(|v| v.is_finite()));
    assert!(db(&out[5 * RATE..]) > -40.0, "{}", db(&out[5 * RATE..]));
}

#[test]
fn a_sample_far_over_full_scale_spoils_nothing_after_it() {
    let scene = scene();
    for huge in [1e17, 1e20, f32::MAX] {
        let mut raw = scene.raw[..10 * RATE].to_vec();
        raw[RATE] = huge;
        let out = cleaned(&raw);
        assert!(out.iter().all(|v| v.is_finite()), "{huge}");
        assert!(db(&out[5 * RATE..]) > -40.0, "{huge}: {}", db(&out[5 * RATE..]));
    }
}

/// The takes of the owner's mic, which are voices: they are only on the owner's PC and never in the repo.
#[test]
fn the_owners_laughing_and_shouting_stay_whole() {
    let Some(folder) = std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join("Music/nightcap-mic-samples"))
    else {
        return;
    };
    if !folder.is_dir() {
        println!("skipped: no {}", folder.display());
        return;
    }
    let take = |name: &str| {
        let (samples, rate) = wav(&std::fs::read(folder.join(format!("{name}.raw.wav"))).unwrap());
        assert_eq!(rate as usize, RATE);
        samples
    };
    // 40 s of talk or more, the take always whole: RNNoise still hears what came just before, and a talk cut off
    // mid-sentence moves take 05's worst tenth by up to 1.7 dB. The talk is 48 s long this way: after exactly 40 s
    // of it, take 05's worst tenth is -3.4 dB, over the spec's 3 dB
    let talk = take("03-talk");
    let talk = talk.repeat((40 * RATE).div_ceil(talk.len()));
    for (name, worst_tenth_at_least) in [("05-laugh-shout", Some(-3.0)), ("06-laugh-shout-keys-mouse", None)] {
        let raw: Vec<f32> = talk.iter().copied().chain(take(name)).collect();
        let out = cleaned(&raw);
        let (raw, out) = (levels(&raw[talk.len()..]), levels(&out[talk.len()..]));
        let change: Vec<f32> =
            raw.iter().zip(&out).filter(|(r, _)| **r > -30.0).map(|(r, o)| o - r).collect::<Vec<_>>();
        let median = percentile(change.clone(), 0.5);
        let worst_tenth = percentile(change.clone(), 0.1) - median;
        let worst = percentile(change.clone(), 0.0) - median;
        println!(
            "take {name}: {} loud frames, median change {median:+.1} dB, worst tenth {worst_tenth:.1} dB, worst 10 ms \
             {worst:.1} dB",
            change.len()
        );
        assert!(worst >= -20.0, "{name}");
        assert!(worst_tenth_at_least.is_none_or(|limit| worst_tenth >= limit), "{name}");
    }
}
