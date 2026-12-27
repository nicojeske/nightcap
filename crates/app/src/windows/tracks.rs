//! What is captured for which Track, kept up to date while recording: process loopbacks of the Game's, the
//! voice apps' and every other playing process (`process_tracks`), and the mic.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::core::{Interface as _, PWSTR};

use super::audio_capture::{Piece, Source, Stream};
use super::procs;
use crate::audio::Track;
use crate::config::AudioSettings;
use crate::devices::{Devices, Mic};
use crate::process_tracks::{Tap, program, taps};
use crate::steam::runs::Process;

/// How often the processes, the audio sessions and the devices are looked at again.
const LOOK: Duration = Duration::from_millis(500);
/// How long until a capture that failed is tried again (some processes can't be captured at all).
const AGAIN_US: i64 = 5_000_000;

/// The captures of one worker, running until dropped.
pub struct Captures {
    pub pieces: Receiver<Piece>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Captures {
    /// `game` holds the pids of the Game's processes, as the main process last said.
    pub fn start(game: Arc<Mutex<HashSet<u32>>>, settings: AudioSettings) -> Result<Captures> {
        let (send, pieces) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                if let Err(e) = keep(&stopping, &game, &settings, send) {
                    log::error!("no sound is recorded: {e:#}");
                }
            })
            .context("starting the audio thread")?;
        Ok(Captures { pieces, stop, thread: Some(thread) })
    }
}

impl Drop for Captures {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Keeps the captures that should be running, running.
fn keep(stop: &AtomicBool, game: &Mutex<HashSet<u32>>, settings: &AudioSettings, pieces: Sender<Piece>) -> Result<()> {
    // SAFETY: once on this thread, which lives as long as its COM objects
    let devices: IMMDeviceEnumerator = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };
    let mut running: HashMap<Tap, Stream> = HashMap::new();
    // the captures that failed, and since when
    let mut failed: HashMap<Tap, i64> = HashMap::new();
    // the mic's device id, and its capture
    let mut mic: Option<(String, Stream)> = None;
    // the processes that had sound to play, with their start times
    let mut playing: HashMap<u32, u64> = HashMap::new();
    let mut nightcap = None;
    let mut source = 0;
    let mut next_source = || {
        source += 1;
        source
    };
    while !stop.load(Ordering::Relaxed) {
        let processes = procs::processes();
        let nightcap = *nightcap.get_or_insert_with(|| parent_of(&processes, std::process::id()));

        let mic_device = mic_device(&devices, settings.mic.as_deref());
        for pid in playing_pids(&devices, mic_device.as_ref()) {
            if let Some(process) = processes.iter().find(|p| p.pid == pid) {
                playing.insert(pid, process.created);
            }
        }
        playing.retain(|&pid, &mut created| processes.iter().any(|p| p.pid == pid && p.created == created));

        let game = game.lock().map(|g| g.clone()).unwrap_or_default();
        let wanted = taps(&processes, &game, &playing.keys().copied().collect(), &settings.voice_apps, nightcap);
        let now = super::now_us();
        failed.retain(|tap, &mut since| wanted.contains(tap) && now - since < AGAIN_US);
        running.retain(|tap, stream| {
            if wanted.contains(tap) && stream.ended() {
                failed.insert(*tap, now);
            }
            wanted.contains(tap) && !stream.ended()
        });
        for tap in wanted {
            if running.contains_key(&tap) || failed.contains_key(&tap) {
                continue;
            }
            match Stream::start(Source::Process(tap.pid), tap.track, next_source(), pieces.clone()) {
                Ok(stream) => {
                    let exe = processes.iter().find(|p| p.pid == tap.pid).map_or("", |p| p.exe.as_str());
                    log::info!("process {} ({exe}) plays on the {:?} Track", tap.pid, tap.track);
                    running.insert(tap, stream);
                }
                Err(e) => log::warn!("process {} can't be captured: {e:#}", tap.pid),
            }
        }

        // a new default device, or the chosen one coming or going
        let id = mic_device.as_ref().and_then(id_of);
        if mic.as_ref().is_some_and(|(of, stream)| Some(of) != id.as_ref() || stream.ended()) {
            mic = None;
        }
        if mic.is_none()
            && let Some(id) = id
        {
            match Stream::start(Source::Device(id.clone()), Track::Mic, next_source(), pieces.clone()) {
                Ok(stream) => {
                    let name = mic_device.as_ref().map(|d| property(d, &PKEY_Device_FriendlyName)).unwrap_or_default();
                    log::info!("the Mic Track records {name}");
                    mic = Some((id, stream));
                }
                Err(e) => log::warn!("the mic can't be captured: {e:#}"),
            }
        }

        let again = super::now_us() + LOOK.as_micros() as i64;
        while super::now_us() < again && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
        }
    }
    // all at once: each takes a moment to end
    for stream in running.values().chain(mic.as_ref().map(|(_, stream)| stream)) {
        stream.stop();
    }
    Ok(())
}

/// The microphones and the programs playing sound now, as the settings window offers them.
pub fn devices() -> Result<Devices> {
    // SAFETY: once per call on a thread of the window's; a thread that has COM already keeps its own
    let devices: IMMDeviceEnumerator = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };
    let mics = endpoints(&devices, eCapture)
        .iter()
        .filter_map(|d| Some(Mic { name: id_of(d)?, label: property(d, &PKEY_Device_FriendlyName) }))
        .collect();
    let processes = procs::processes();
    let playing = playing_pids(&devices, mic_device(&devices, None).as_ref());
    // by the name the Voice Track matches
    let mut apps: Vec<String> = processes
        .iter()
        .filter(|p| p.pid != std::process::id() && playing.contains(&p.pid))
        .map(|p| program(&p.exe).to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    apps.sort_by_key(|a| a.to_lowercase());
    apps.dedup();
    Ok(Devices { mics, apps })
}

fn parent_of(processes: &[Process], pid: u32) -> u32 {
    processes.iter().find(|p| p.pid == pid).map_or(pid, |p| p.parent)
}

/// The capture device the Mic Track records: the chosen one (by endpoint id or name), else the system's
/// default. None: that one isn't there.
fn mic_device(devices: &IMMDeviceEnumerator, chosen: Option<&str>) -> Option<IMMDevice> {
    // SAFETY: COM calls on the enumerator's thread
    unsafe {
        let Some(chosen) = chosen else { return devices.GetDefaultAudioEndpoint(eCapture, eConsole).ok() };
        endpoints(devices, eCapture)
            .into_iter()
            .find(|d| id_of(d).as_deref() == Some(chosen) || property(d, &PKEY_Device_FriendlyName) == chosen)
    }
}

fn endpoints(devices: &IMMDeviceEnumerator, flow: windows::Win32::Media::Audio::EDataFlow) -> Vec<IMMDevice> {
    // SAFETY: COM calls on the enumerator's thread
    unsafe {
        let Ok(all) = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return vec![] };
        (0..all.GetCount().unwrap_or(0)).filter_map(|i| all.Item(i).ok()).collect()
    }
}

/// The pids with an audio session on an output device, system sounds aside.
///
/// An app that only plays into the virtual cable the mic is the other end of isn't heard: it feeds the mic,
/// as a soundboard does, and is on no Track of its own.
fn playing_pids(devices: &IMMDeviceEnumerator, mic: Option<&IMMDevice>) -> Vec<u32> {
    // SAFETY: COM calls on the enumerator's thread
    unsafe {
        let default = devices.GetDefaultAudioEndpoint(eRender, eConsole).ok().as_ref().and_then(id_of);
        // only software devices: a USB headset's mic and speakers are one device too
        let cable = mic
            .filter(|m| property(m, &PKEY_Device_EnumeratorName).eq_ignore_ascii_case("ROOT"))
            .map(|m| property(m, &PKEY_DeviceInterface_FriendlyName));
        let mut pids = vec![];
        for device in endpoints(devices, eRender) {
            let feeds_mic = cable.as_ref().is_some_and(|c| *c == property(&device, &PKEY_DeviceInterface_FriendlyName));
            if feeds_mic && id_of(&device) != default {
                continue;
            }
            let mut sessions = || -> windows::core::Result<()> {
                let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
                let all = manager.GetSessionEnumerator()?;
                for i in 0..all.GetCount()? {
                    let session: IAudioSessionControl2 = all.GetSession(i)?.cast()?;
                    // S_OK says it is the system's sounds; they belong to no process of their own
                    if session.IsSystemSoundsSession().0 != 0 && session.GetState()? != AudioSessionStateExpired {
                        pids.extend(session.GetProcessId().ok().filter(|&pid| pid != 0));
                    }
                }
                Ok(())
            };
            // a device that just went away has no sessions
            let _ = sessions();
        }
        pids
    }
}

fn id_of(device: &IMMDevice) -> Option<String> {
    // SAFETY: the string is ours to free
    unsafe { take_string(device.GetId().ok()?) }
}

/// A text property of the device; empty if it has none.
fn property(device: &IMMDevice, key: &PROPERTYKEY) -> String {
    // SAFETY: COM calls; the string is ours to free
    unsafe {
        let get = || -> windows::core::Result<PWSTR> {
            let value = device.OpenPropertyStore(STGM_READ)?.GetValue(key)?;
            PropVariantToStringAlloc(&value)
        };
        get().ok().and_then(|s| take_string(s)).unwrap_or_default()
    }
}

/// # Safety
/// `s` is a string allocated by COM, not used again.
unsafe fn take_string(s: PWSTR) -> Option<String> {
    // SAFETY: as promised
    unsafe {
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0.cast()));
        out
    }
}
