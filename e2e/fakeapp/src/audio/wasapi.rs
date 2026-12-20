//! WASAPI shared-mode playback, the normal Windows path. The stream name becomes the audio
//! session's display name; Nightcap matches the process, by its tree, not this name.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::core::HSTRING;

use super::{Sink, Stream};
use crate::contract::CONTRACT;

pub struct Wasapi {
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
    started: bool,
}

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

fn friendly_name(dev: &IMMDevice) -> Result<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ)?;
        let v = store.GetValue(&PKEY_Device_FriendlyName)?;
        let s = PropVariantToStringAlloc(&v)?;
        let out = s.to_string()?;
        CoTaskMemFree(Some(s.0 as _));
        Ok(out)
    }
}

impl Wasapi {
    pub fn open(s: &Stream) -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = match s.device {
                None => en.GetDefaultAudioEndpoint(eRender, eConsole).context("no default playback device")?,
                Some(want) => {
                    let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
                    let mut names = vec![];
                    let mut found = None;
                    for i in 0..all.GetCount()? {
                        let d = all.Item(i)?;
                        let name = friendly_name(&d)?;
                        if found.is_none() && name.to_lowercase().contains(&want.to_lowercase()) {
                            found = Some(d);
                        }
                        names.push(name);
                    }
                    match found {
                        Some(d) => d,
                        None => bail!("no playback device matching {want:?}; there are {names:?}"),
                    }
                }
            };
            eprintln!("fakeapp: playing on {:?}", friendly_name(&dev)?);
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let (rate, ch) = (CONTRACT.audio.sample_rate, CONTRACT.audio.channels);
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: ch,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * ch as u32 * 4,
                nBlockAlign: ch * 4,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                400_000, // 40 ms, in 100 ns
                0,
                &fmt,
                None,
            )?;
            let session: IAudioSessionControl = client.GetService()?;
            session.SetDisplayName(&HSTRING::from(s.stream), std::ptr::null())?;
            let size = client.GetBufferSize()?;
            let render = client.GetService()?;
            Ok(Self { client, render, size, started: false })
        }
    }
}

impl Sink for Wasapi {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        let ch = CONTRACT.audio.channels as usize;
        let mut rest = samples;
        while !rest.is_empty() {
            let free = unsafe { self.size - self.client.GetCurrentPadding()? } as usize;
            if free == 0 {
                if !self.started {
                    unsafe { self.client.Start()? };
                    self.started = true;
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let n = free.min(rest.len() / ch);
            unsafe {
                let buf = self.render.GetBuffer(n as u32)?;
                std::ptr::copy_nonoverlapping(rest.as_ptr(), buf as *mut f32, n * ch);
                self.render.ReleaseBuffer(n as u32, 0)?;
            }
            rest = &rest[n * ch..];
        }
        if !self.started {
            unsafe { self.client.Start()? };
            self.started = true;
        }
        Ok(())
    }

    fn latency(&mut self) -> Result<Duration> {
        let (padding, stream) = unsafe { (self.client.GetCurrentPadding()?, self.client.GetStreamLatency()?) };
        Ok(Duration::from_secs_f64(padding as f64 / CONTRACT.audio.sample_rate as f64)
            + Duration::from_nanos(stream as u64 * 100))
    }
}

impl Drop for Wasapi {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
