//! What the PC plays: WASAPI loopback of the default output, as 48 kHz stereo floats with the time each
//! piece was played. Nothing arrives while nothing plays.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};

use crate::recording::writer::SAMPLE_RATE;

const CHANNELS: usize = 2;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const FLOAT: u16 = 3;

pub struct Piece {
    /// When the first sample was played, on the performance counter's clock in microseconds.
    pub at_us: i64,
    /// Interleaved stereo.
    pub samples: Vec<f32>,
}

/// The capture, running on its own thread until dropped.
pub struct Capture {
    pub pieces: Receiver<Piece>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn start() -> Result<Capture> {
        let (send, pieces) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::Builder::new()
            .name("loopback".into())
            .spawn(move || {
                // SAFETY: once on this thread, which lives as long as its COM objects
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let mut failed = false;
                while !stopping.load(Ordering::Relaxed) {
                    // ends when the device goes away: then the new default is taken
                    if let Err(e) = loopback(&stopping, &send) {
                        if !failed {
                            log::warn!("what the PC plays can't be captured: {e:#}");
                        }
                        failed = true;
                        thread::sleep(Duration::from_millis(500));
                    }
                }
            })
            .context("starting the audio thread")?;
        Ok(Capture { pieces, stop, thread: Some(thread) })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn loopback(stop: &AtomicBool, pieces: &Sender<Piece>) -> Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * 4,
        nBlockAlign: CHANNELS as u16 * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags =
        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // SAFETY: COM calls with the format above; the buffer lasts 500 ms (in 100 ns units)
    let (client, capture) = unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).context("no default output")?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &format, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        (client, capture)
    };
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(10));
        // SAFETY: each buffer is read for the frames it says, then released
        unsafe {
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let count = frames as usize * CHANNELS;
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    vec![0.0; count]
                } else {
                    std::slice::from_raw_parts(data.cast::<f32>(), count).to_vec()
                };
                capture.ReleaseBuffer(frames)?;
                // the packet's stamp is in 100 ns units; a broken one is about now
                let at_us = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                    super::now_us() - i64::from(frames) * 1_000_000 / i64::from(SAMPLE_RATE)
                } else {
                    (qpc / 10) as i64
                };
                if pieces.send(Piece { at_us, samples }).is_err() {
                    break;
                }
            }
        }
    }
    // SAFETY: started above
    unsafe { client.Stop()? };
    Ok(())
}
