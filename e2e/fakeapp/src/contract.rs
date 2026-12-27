//! The analysis contract (`contract.json`), shared with the e2e harness, and the pure
//! functions that follow from it: the tone each role plays and the frame code it draws.
use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::LazyLock;

use serde::Deserialize;

pub const JSON: &str = include_str!("../contract.json");

pub static CONTRACT: LazyLock<Contract> = LazyLock::new(|| serde_json::from_str(JSON).expect("contract.json is valid"));

#[derive(Debug, Deserialize)]
pub struct Contract {
    pub audio: Audio,
    pub roles: BTreeMap<String, Role>,
    pub video: Video,
}

#[derive(Debug, Deserialize)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub amplitude: f64,
    pub pulse: Pulse,
}

#[derive(Debug, Deserialize)]
pub struct Pulse {
    pub period_ms: f64,
    pub on_ms: f64,
    pub ramp_ms: f64,
}

#[derive(Debug, Deserialize)]
pub struct Role {
    pub tone_hz: f64,
    pub offset_ms: f64,
    pub process: String,
    pub stream: String,
    pub window: bool,
}

#[derive(Debug, Deserialize)]
pub struct Video {
    pub default_size: [u32; 2],
    pub default_fps: f64,
    pub grid: [u32; 2],
    pub black: f32,
    pub white: f32,
    pub text: f32,
    pub calibration: Row,
    pub payload: Payload,
    pub flash: Cells,
    pub sweep: Row,
    pub noise: Cells,
    pub patches: Patches,
}

#[derive(Debug, Deserialize)]
pub struct Patches {
    pub paper_white_nits: f32,
    pub rows: [u32; 2],
    pub width: u32,
    pub items: Vec<Patch>,
}

#[derive(Debug, Deserialize)]
pub struct Patch {
    pub col: u32,
    /// Linear BT.709 light relative to SDR white.
    pub linear: [f32; 3],
}

#[derive(Debug, Deserialize)]
pub struct Row {
    pub row: u32,
}

#[derive(Debug, Deserialize)]
pub struct Payload {
    pub rows: [u32; 2],
}

#[derive(Debug, Deserialize)]
pub struct Cells {
    /// [col0, row0, col1, row1), half-open.
    pub cells: [u32; 4],
}

impl Contract {
    pub fn role(&self, name: &str) -> &Role {
        &self.roles[name]
    }
}

/// Where `t_ms` falls in the role's pulse: Some(ms since the pulse began) while it is on.
fn pulse_phase(role: &Role, t_ms: f64) -> Option<f64> {
    let p = &CONTRACT.audio.pulse;
    let u = (t_ms - role.offset_ms).rem_euclid(p.period_ms);
    (u < p.on_ms).then_some(u)
}

/// Whether the role's tone is on at `t_ms`, ramps ignored (what the flash shows).
pub fn tone_on(role: &Role, t_ms: f64) -> bool {
    pulse_phase(role, t_ms).is_some()
}

/// The role's signal at `t_s` seconds since start, in -1..1.
pub fn sample(role: &Role, t_s: f64) -> f32 {
    let Some(u) = pulse_phase(role, t_s * 1000.0) else {
        return 0.0;
    };
    let p = &CONTRACT.audio.pulse;
    let edge = u.min(p.on_ms - u) / p.ramp_ms;
    let env = if edge >= 1.0 { 1.0 } else { 0.5 - 0.5 * (PI * edge).cos() };
    (CONTRACT.audio.amplitude * env * (2.0 * PI * role.tone_hz * t_s).sin()) as f32
}

/// CRC-8, poly 0x07, init 0, no reflection, no final xor.
pub fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

/// The 64 payload bits, most significant first: frame (32), time_ms mod 2^24 (24), crc8 (8).
pub fn payload(frame: u32, time_ms: u64) -> u64 {
    let head = (u64::from(frame) << 24) | (time_ms & 0xff_ffff);
    let bytes = head.to_be_bytes();
    (head << 8) | u64::from(crc8(&bytes[1..8]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc8_matches_the_standard_check_value() {
        assert_eq!(crc8(b"123456789"), 0xF4);
    }

    #[test]
    fn payload_packs_fields_msb_first() {
        let p = payload(0x0102_0304, 0x0A0B0C);
        assert_eq!(p >> 32, 0x0102_0304);
        assert_eq!((p >> 8) & 0xff_ffff, 0x0A0B0C);
        assert_eq!((p & 0xff) as u8, crc8(&[1, 2, 3, 4, 0x0A, 0x0B, 0x0C]));
    }

    #[test]
    fn roles_tile_the_period_with_one_tone_at_a_time() {
        let c = &*CONTRACT;
        for t in (0..2000).map(|ms| ms as f64 + 0.5) {
            let on: Vec<_> = c.roles.values().filter(|r| tone_on(r, t)).collect();
            assert_eq!(on.len(), 1, "at {t} ms");
        }
    }

    #[test]
    fn sample_is_silent_off_pulse_and_ramps_in() {
        let game = CONTRACT.role("game");
        assert_eq!(sample(game, 0.5), 0.0);
        assert_eq!(sample(game, 0.0), 0.0);
        assert!(sample(game, 0.1).abs() <= CONTRACT.audio.amplitude as f32);
    }
}
