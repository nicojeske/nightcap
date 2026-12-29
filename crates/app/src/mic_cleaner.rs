//! The cleaning of the mic (ADR 0005): RNNoise takes the noise and softens clicks, with a share of the raw mic
//! mixed back in so that laughs and shouts stay whole, and WebRTC's automatic gain (AGC2) evens out the level.
//! Mono, 48 kHz, in frames of 10 ms. The chain and its numbers were chosen by ear.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

use anyhow::{Context as _, Result, ensure};

/// The samples of one frame.
pub const FRAME: usize = 480;
/// How many samples behind its input the output is: RNNoise's delay. AGC2 adds none.
pub const DELAY: usize = 960;
/// How much of the raw mic is in what goes into the gain: 18 dB down.
const RAW: f32 = 0.126;

unsafe extern "C" {
    fn rnnoise_model_from_buffer(ptr: *const c_void, len: c_int) -> *mut c_void;
    fn rnnoise_create(model: *mut c_void) -> *mut c_void;
    fn rnnoise_process_frame(state: *mut c_void, out: *mut f32, input: *const f32) -> f32;
    fn rnnoise_destroy(state: *mut c_void);
}

/// RNNoise reads the model's arrays in place, as floats and ints.
#[repr(align(64))]
struct Aligned<T: ?Sized>(T);

static WEIGHTS: &Aligned<[u8]> = &Aligned(*include_bytes!("../rnnoise/weights.bin"));

/// RNNoise's state for one stream.
struct RnNoise(NonNull<c_void>);

impl RnNoise {
    fn new(weights: &'static [u8]) -> Result<RnNoise> {
        // SAFETY: the weights live for ever. The model (a pointer and a length) is left allocated:
        // rnnoise_model_free would close a file it never set.
        let model = unsafe { rnnoise_model_from_buffer(weights.as_ptr().cast(), c_int::try_from(weights.len())?) };
        ensure!(!model.is_null(), "no memory for RNNoise's model");
        // SAFETY: the model is from just above
        let state = unsafe { rnnoise_create(model) };
        NonNull::new(state).map(RnNoise).context("RNNoise refuses its model")
    }

    fn process(&mut self, out: &mut [f32; FRAME], input: &[f32; FRAME]) {
        // SAFETY: the state is this stream's, and both buffers hold a frame
        unsafe { rnnoise_process_frame(self.0.as_ptr(), out.as_mut_ptr(), input.as_ptr()) };
    }
}

impl Drop for RnNoise {
    fn drop(&mut self) {
        // SAFETY: created by rnnoise_create, and dropped once
        unsafe { rnnoise_destroy(self.0.as_ptr()) };
    }
}

/// The state of the cleaning of one Recording's mic.
pub struct Cleaner {
    rnnoise: RnNoise,
    gain: sonora::AudioProcessing,
    /// The raw mic, held back to line up with what RNNoise hands out.
    raw: VecDeque<f32>,
}

impl Cleaner {
    pub fn new() -> Result<Cleaner> {
        Cleaner::with_weights(&WEIGHTS.0)
    }

    fn with_weights(weights: &'static [u8]) -> Result<Cleaner> {
        use sonora::config::{AdaptiveDigital, Config, GainController2, MaxProcessingRate, Pipeline};
        let gain = sonora::AudioProcessing::builder()
            .config(Config {
                pipeline: Pipeline {
                    maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                    ..Default::default()
                },
                gain_controller2: Some(GainController2 {
                    adaptive_digital: Some(AdaptiveDigital::default()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .capture_config(sonora::StreamConfig::new(48_000, 1))
            .build();
        Ok(Cleaner { rnnoise: RnNoise::new(weights)?, gain, raw: VecDeque::from(vec![0.0; DELAY]) })
    }

    /// The next frame of the mic goes in; the cleaned frame from [`DELAY`] samples earlier comes out. The
    /// samples have to be finite and not far over full scale: the state would carry a bad one
    /// along, and RNNoise's sums overflow on a huge one.
    pub fn process(&mut self, frame: &[f32; FRAME]) -> [f32; FRAME] {
        // RNNoise works on the 16-bit scale
        let scaled = frame.map(|v| v * 32768.0);
        let mut clean = [0.0; FRAME];
        self.rnnoise.process(&mut clean, &scaled);
        self.raw.extend(frame);
        for (v, raw) in clean.iter_mut().zip(self.raw.drain(..FRAME)) {
            *v = *v / 32768.0 * (1.0 - RAW) + raw * RAW;
        }
        let mut out = [0.0; FRAME];
        if let Err(e) = self.gain.process_capture_f32(&[&clean], &mut [&mut out]) {
            log::warn!("can't even out the mic's level: {e}");
            return clean;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_model_is_an_error_not_a_crash() {
        static BROKEN: Aligned<[u8; 128]> = Aligned([7; 128]);
        assert!(Cleaner::with_weights(&BROKEN.0).is_err());
        assert!(Cleaner::new().is_ok());
    }
}
