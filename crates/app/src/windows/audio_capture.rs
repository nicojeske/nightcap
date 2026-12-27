//! One WASAPI capture on its own thread, of a process and its children (process loopback) or of a capture device (the
//! mic), as 48 kHz stereo floats with the time each piece was played.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IAgileObject, IAgileObject_Impl,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HSTRING, Interface as _, Ref, implement};

use crate::audio::Track;
use crate::recording::writer::SAMPLE_RATE;

const CHANNELS: usize = 2;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const FLOAT: u16 = 3;

pub struct Piece {
    pub track: Track,
    /// Which capture it is from: each has its own timing.
    pub source: u32,
    /// When the first sample was played, on the performance counter's clock in microseconds.
    pub at_us: i64,
    /// Interleaved stereo.
    pub samples: Vec<f32>,
}

/// What a capture takes.
pub enum Source {
    /// Everything the process `pid` and its children play, on whatever device.
    Process(u32),
    /// A capture device, by its endpoint id.
    Device(String),
}

/// The capture, running until dropped or until it fails (say, its device goes away).
pub struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn start(from: Source, track: Track, source: u32, pieces: Sender<Piece>) -> Result<Stream> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::Builder::new()
            .name(format!("audio {source}"))
            .spawn(move || {
                // SAFETY: once on this thread, which lives as long as its COM objects
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let send = |at_us, samples| pieces.send(Piece { track, source, at_us, samples }).is_ok();
                if let Err(e) = capture(&from, &stopping, send) {
                    log::warn!("a capture for the {track:?} Track ended: {e:#}");
                }
            })
            .context("starting an audio thread")?;
        Ok(Stream { stop, thread: Some(thread) })
    }

    pub fn ended(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Asks the thread to end, without waiting for it.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An auto-reset event, closed when dropped.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: ours
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Signals that the activation is done. Agile: the system calls it on its own thread.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activated(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

impl IAgileObject_Impl for Activated_Impl {}

/// An audio client that captures the process `pid` and its children.
fn process_loopback(pid: u32) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // dropping it would clear it, which frees a blob the system allocated; this one is ours
    let mut property = ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: the variant is a blob that points at `params`, which outlives the activation; it is never cleared,
    // so nothing frees the blob (`ManuallyDrop`). The handler and the results are COM objects of this thread.
    unsafe {
        let inner = &mut *property.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: (&raw mut params).cast() };
        let (done, waiting) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*property),
            &handler,
        )?;
        waiting.recv_timeout(Duration::from_secs(5)).context("the loopback was never activated")?;
        let mut result = windows::core::HRESULT(0);
        let mut client = None;
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        Ok(client.context("no audio client")?.cast()?)
    }
}

/// Captures until `stop` or `send` says nobody listens.
fn capture(from: &Source, stop: &AtomicBool, send: impl Fn(i64, Vec<f32>) -> bool) -> Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * 4,
        nBlockAlign: CHANNELS as u16 * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let client = match from {
        Source::Process(pid) => {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            process_loopback(*pid).with_context(|| format!("the loopback of process {pid}"))?
        }
        // SAFETY: COM calls on this thread
        Source::Device(id) => unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            devices.GetDevice(&HSTRING::from(id))?.Activate(CLSCTX_ALL, None)?
        },
    };
    // SAFETY: the format above; the buffer lasts 500 ms (in 100 ns units); the event outlives the client
    let (event, client, capture) = unsafe {
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &format, None)?;
        let event = Event(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(event.0)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        (event, client, capture)
    };
    // where the next packet starts if its own stamp is broken: right after the last one (the Mixer takes a
    // later time as sound lost in between)
    let mut next_us = None;
    'capture: while !stop.load(Ordering::Relaxed) {
        // SAFETY: the event is ours; each buffer is read for the frames it says, then released
        unsafe {
            WaitForSingleObject(event.0, 100);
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
                // the packet's stamp is in 100 ns units
                let duration = i64::from(frames) * 1_000_000 / i64::from(SAMPLE_RATE);
                let at_us = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                    next_us.unwrap_or_else(|| super::now_us() - duration)
                } else {
                    (qpc / 10) as i64
                };
                next_us = Some(at_us + duration);
                if !send(at_us, samples) {
                    break 'capture;
                }
            }
        }
    }
    // SAFETY: started above
    unsafe { client.Stop()? };
    Ok(())
}
