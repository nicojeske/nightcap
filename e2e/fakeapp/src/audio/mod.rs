//! Each role's tone, played through the platform's normal audio API and locked to the same
//! clock (T0) as the game role's frames, or written to a WAV file. Also plays a WAV file (speech for the mic).
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use crate::contract::{self, CONTRACT, Role};

#[cfg(all(target_os = "linux", feature = "audio"))]
mod pulse;
#[cfg(windows)]
mod wasapi;

/// A playback stream taking interleaved f32 frames at the contract's rate and channel count.
pub trait Sink {
    /// Blocks until all of `samples` is queued.
    fn write(&mut self, samples: &[f32]) -> Result<()>;
    /// How long until the last queued sample is heard.
    fn latency(&mut self) -> Result<Duration>;
}

// WASAPI has no client name (the process name is it), and a silent build opens nothing
#[cfg_attr(any(windows, not(feature = "audio")), allow(dead_code))]
pub struct Stream<'a> {
    pub app: &'a str,
    pub stream: &'a str,
    pub device: Option<&'a str>,
}

pub fn open(s: &Stream) -> Result<Box<dyn Sink>> {
    #[cfg(all(target_os = "linux", feature = "audio"))]
    return Ok(Box::new(pulse::Pulse::open(s)?));
    #[cfg(all(target_os = "linux", not(feature = "audio")))]
    {
        let _ = s;
        anyhow::bail!("this build plays no sound: run it with --no-audio")
    }
    #[cfg(windows)]
    return Ok(Box::new(wasapi::Wasapi::open(s)?));
}

const CHUNK: usize = 480; // 10 ms

fn fill(role: &Role, buf: &mut Vec<f32>, first: u64, offset_s: f64) {
    let (rate, ch) = (CONTRACT.audio.sample_rate as f64, CONTRACT.audio.channels as usize);
    buf.clear();
    for n in first..first + CHUNK as u64 {
        let v = contract::sample(role, offset_s + n as f64 / rate);
        buf.extend(std::iter::repeat_n(v, ch));
    }
}

/// Plays the role's tone until `until` or `stop`. The first 10 ms are silence; from the
/// latency reported after them, sample n is heard at P0 + n/rate and carries the pattern at
/// that time since `t0`, so the tone lines up with the frames drawn at the same moment.
///
/// If the stream underruns (a starved host or VM), later samples are heard later than that: one
/// stall shifted the sound by over half a second for the rest of a run. So every 100 ms it checks
/// when the last queued sample will be heard, and late twice in a row it skips ahead by the smaller
/// lateness: the pulse in flight is cut, but the tone stays locked to the clock. "Late" is 30 ms on
/// Linux and 150 ms on Windows, where the VM's buffer padding jitters by tens of ms (at 30 ms it cut
/// hundreds of pulses in one run).
pub fn play(
    role: &Role,
    sink: &mut dyn Sink,
    t0: Instant,
    until: Option<Instant>,
    stop: &Arc<AtomicBool>,
) -> Result<()> {
    let (rate, ch) = (CONTRACT.audio.sample_rate as f64, CONTRACT.audio.channels as usize);
    let mut buf = vec![0.0; CHUNK * ch];
    sink.write(&buf)?;
    let mut n = CHUNK as u64;
    let heard_last = Instant::now() + sink.latency()?;
    let p0 = heard_last.checked_sub(Duration::from_secs_f64(n as f64 / rate)).unwrap_or(t0);
    let offset_s = p0.saturating_duration_since(t0).as_secs_f64();
    eprintln!("fakeapp: audio sample 0 at t={:.1} ms", offset_s * 1000.0);
    let late_after = Duration::from_millis(if cfg!(windows) { 150 } else { 30 });
    let (mut chunks, mut was_late) = (0u32, None::<Duration>);
    while !stop.load(Ordering::Relaxed) && until.is_none_or(|u| Instant::now() < u) {
        fill(role, &mut buf, n, offset_s);
        sink.write(&buf)?;
        n += CHUNK as u64;
        chunks += 1;
        if chunks.is_multiple_of(10) {
            let heard = Instant::now() + sink.latency()?;
            let due = p0 + Duration::from_secs_f64(n as f64 / rate);
            let late = heard.checked_duration_since(due).filter(|l| *l > late_after);
            if let (Some(now), Some(before)) = (late, was_late) {
                let skip = now.min(before);
                n += (skip.as_secs_f64() * rate).round() as u64;
                eprintln!(
                    "fakeapp: audio {:.0} ms behind the clock (an underrun): skipped ahead",
                    skip.as_secs_f64() * 1e3
                );
                was_late = None;
            } else {
                was_late = late;
            }
        }
    }
    Ok(())
}

/// Plays a WAV file in the contract's format (16-bit PCM, 48 kHz stereo, a plain 44-byte header, as Python's
/// `wave` writes it) until it ends or `stop`.
pub fn play_wav(path: &Path, sink: &mut dyn Sink, stop: &AtomicBool) -> Result<()> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let samples = wav_samples(&bytes).with_context(|| format!("{}", path.display()))?;
    let ch = CONTRACT.audio.channels as usize;
    for chunk in samples.chunks(CHUNK * ch) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        sink.write(chunk)?;
    }
    // what is still queued
    std::thread::sleep(sink.latency()?);
    Ok(())
}

fn wav_samples(bytes: &[u8]) -> Result<Vec<f32>> {
    let (rate, ch) = (CONTRACT.audio.sample_rate, CONTRACT.audio.channels);
    let header = bytes.get(..44).context("too short for a WAV")?;
    let le16 = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let le32 = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    ensure!(
        &header[..4] == b"RIFF"
            && &header[8..16] == b"WAVEfmt "
            && &header[36..40] == b"data"
            && (le16(20), le16(22), le32(24), le16(34)) == (1, ch, rate, 16),
        "not a 16-bit PCM WAV of {ch} channels at {rate} Hz"
    );
    Ok(bytes[44..].as_chunks::<2>().0.iter().map(|&b| f32::from(i16::from_le_bytes(b)) / 32768.0).collect())
}

/// Writes `seconds` of the role's tone, from t = 0, as a 16-bit PCM WAV.
pub fn write_wav(role: &Role, seconds: f64, path: &Path) -> Result<()> {
    let (rate, ch) = (CONTRACT.audio.sample_rate, CONTRACT.audio.channels);
    let frames = (seconds * rate as f64).round() as u64;
    let data_len = (frames * ch as u64 * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * ch as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(ch * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for n in 0..frames {
        let v = (contract::sample(role, n as f64 / rate as f64) * 32767.0).round() as i16;
        for _ in 0..ch {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::File::create(path).and_then(|mut f| f.write_all(&out)).with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_is_read_back_as_written() {
        let role = CONTRACT.role("mic");
        let path = std::env::temp_dir().join(format!("fakeapp-play-{}.wav", std::process::id()));
        write_wav(role, 1.0, &path).unwrap();
        let samples = wav_samples(&std::fs::read(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        let samples = samples.unwrap();
        assert_eq!(samples.len(), 2 * CONTRACT.audio.sample_rate as usize);
        // the mic's pulse starts 750 ms into each second
        assert!(samples[..2 * 36_000].iter().all(|&v| v == 0.0));
        assert!(samples[2 * 36_000..].iter().any(|&v| v.abs() > 0.2));
        assert!(wav_samples(b"RIFF").is_err());
    }
}
