//! The sounds a press of the Marker hotkey makes. They are Nightcap's own, on no Track: on Linux the
//! stream carries Nightcap's name (`linux::routing`), on Windows they come from Nightcap's process, which no
//! capture includes.

const RATE: u32 = 48_000;
const AMPLITUDE: f32 = 0.25;

/// Tones as (Hz, milliseconds); 0 Hz is a pause. Whole hundreds, as e2e's analysis listens for them.
const MARKED: &[(u32, u32)] = &[(1200, 60), (1800, 90)];
const IGNORED: &[(u32, u32)] = &[(400, 80), (0, 60), (400, 80)];

/// A 16-bit mono WAV file of `tones`, each faded in and out.
fn wav(tones: &[(u32, u32)]) -> Vec<u8> {
    let mut samples = Vec::new();
    for &(hz, ms) in tones {
        let length = (RATE * ms / 1000) as usize;
        let ramp = (RATE / 200) as f32;
        for i in 0..length {
            let fade = (i.min(length - 1 - i) as f32 / ramp).min(1.0);
            let phase = std::f32::consts::TAU * hz as f32 * i as f32 / RATE as f32;
            samples.push((phase.sin() * fade * AMPLITUDE * f32::from(i16::MAX)) as i16);
        }
    }
    let data = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    for field in [16, 1 | 1 << 16, RATE, RATE * 2, 2 | 16 << 16] {
        out.extend_from_slice(&u32::to_le_bytes(field));
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    samples.iter().for_each(|s| out.extend_from_slice(&s.to_le_bytes()));
    out
}

fn tones(marked: bool) -> &'static [(u32, u32)] {
    if marked { MARKED } else { IGNORED }
}

/// Plays the sound of a press without waiting for it.
pub fn play(marked: bool) {
    let sound = wav(tones(marked));
    std::thread::spawn(move || {
        if let Err(e) = output(&sound, marked) {
            log::warn!("no Marker sound: {e:#}");
        }
    });
}

#[cfg(target_os = "linux")]
fn output(sound: &[u8], marked: bool) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR isn't set")?;
    let name = if marked { "nightcap-marked.wav" } else { "nightcap-ignored.wav" };
    let file = std::path::PathBuf::from(runtime).join(name);
    crate::recording::writer::write_atomically(&file, sound)?;
    let props = format!("{{ application.name = \"{}\" }}", crate::linux::routing::OWN_APP);
    let status = std::process::Command::new("pw-play").arg("-P").arg(props).arg(&file).status();
    anyhow::ensure!(status.context("running pw-play")?.success(), "pw-play failed");
    Ok(())
}

#[cfg(windows)]
fn output(sound: &[u8], _marked: bool) -> anyhow::Result<()> {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
    use windows::core::PCWSTR;
    // SAFETY: with SND_MEMORY the pointer is the WAV file itself, which outlives this synchronous call
    let played = unsafe { PlaySoundW(PCWSTR(sound.as_ptr().cast()), None, SND_MEMORY | SND_SYNC | SND_NODEFAULT) };
    anyhow::ensure!(played.as_bool(), "PlaySound failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_sounds_are_short_wav_files_that_differ() {
        for marked in [true, false] {
            let file = wav(tones(marked));
            assert_eq!(&file[..4], b"RIFF");
            assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize, file.len() - 8);
            assert!((file.len() - 44) / 2 < RATE as usize / 2, "longer than half a second");
        }
        assert_ne!(wav(tones(true)), wav(tones(false)));
    }
}
