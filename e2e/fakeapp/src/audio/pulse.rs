//! PulseAudio's simple API (pipewire-pulse in the session and on the desktop), as Discord uses.
//! PipeWire takes the client's `application.process.binary` from the executable's name.
use std::time::Duration;

use anyhow::{Result, anyhow};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;

use super::{Sink, Stream};
use crate::contract::CONTRACT;

pub struct Pulse(Simple);

impl Pulse {
    pub fn open(s: &Stream) -> Result<Self> {
        let spec =
            Spec { format: Format::F32le, rate: CONTRACT.audio.sample_rate, channels: CONTRACT.audio.channels as u8 };
        let bytes_per_ms = spec.rate * spec.channels as u32 * 4 / 1000;
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: 40 * bytes_per_ms,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        Simple::new(None, s.app, Direction::Playback, s.device, s.stream, &spec, None, Some(&attr))
            .map(Pulse)
            .map_err(|e| anyhow!("pulse: open playback stream: {e}"))
    }
}

impl Sink for Pulse {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        self.0.write(bytemuck::cast_slice(samples)).map_err(|e| anyhow!("pulse: write: {e}"))
    }
    fn latency(&mut self) -> Result<Duration> {
        let us = self.0.get_latency().map_err(|e| anyhow!("pulse: latency: {e}"))?;
        Ok(Duration::from_micros(us.0))
    }
}
