//! What the window's Video section shows: the settings, whether AV1 is offered here, and what an hour of
//! footage would take at each quality, for the Game window's size (1080p while idle).

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use serde::Serialize;

use crate::config::VideoPrefs;
use crate::encode::{Codec, Quality, bitrate, gb_per_hour};

/// The size assumed while no Game is recorded.
const IDLE_SIZE: (u32, u32) = (1920, 1080);

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct VideoInfo {
    #[serde(flatten)]
    pub prefs: VideoPrefs,
    /// AV1 can be chosen: `av1_nvenc` opens on this PC.
    pub av1: bool,
    pub width: u32,
    pub height: u32,
    /// The size is the recorded Game window's, not the assumed one.
    pub game_window: bool,
    pub gb_per_hour: GbPerHour,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct GbPerHour {
    pub low: f64,
    pub standard: f64,
    pub high: f64,
}

impl VideoInfo {
    /// `window` is the size of the Game window being recorded, if one is.
    pub fn new(prefs: VideoPrefs, av1: bool, window: Option<(u32, u32)>) -> VideoInfo {
        let (width, height) = window.unwrap_or(IDLE_SIZE);
        // a chosen AV1 that doesn't open here is recorded as HEVC
        let codec = if av1 { prefs.codec } else { Codec::Hevc };
        let at = |quality| gb_per_hour(bitrate(width, height, quality, codec));
        let gb_per_hour = GbPerHour { low: at(Quality::Low), standard: at(Quality::Standard), high: at(Quality::High) };
        VideoInfo { prefs, av1, width, height, game_window: window.is_some(), gb_per_hour }
    }
}

/// The video size of the newest Recording of `appid` under `root`, as its manifest says (none until its first
/// chunk is written). While the Game is recorded, that is its window's size.
pub fn recorded_size(root: &Path, appid: u32) -> Option<(u32, u32)> {
    let prefix = format!("bg_{appid}_");
    let folders = std::fs::read_dir(root.join("video")).ok()?.flatten();
    let newest = folders.map(|f| f.file_name()).filter(|n| n.to_string_lossy().starts_with(&prefix)).max()?;
    let manifest = std::fs::read_to_string(root.join("video").join(newest).join("session.mpd")).ok()?;
    let value = |name: &str| manifest.split_once(&format!(" {name}=\""))?.1.split_once('"')?.0.parse().ok();
    Some((value("width")?, value("height")?))
}

/// Whether `av1_nvenc` opens on this PC. Asked once, of a process of its own (`nightcap probe-av1`): the
/// NVIDIA driver stays out of the main process.
pub fn av1_opens() -> bool {
    static OPENS: OnceLock<bool> = OnceLock::new();
    *OPENS.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else { return false };
        let mut command = Command::new(exe);
        command.arg("probe-av1");
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(
            &mut command,
            windows::Win32::System::Threading::CREATE_NO_WINDOW.0,
        );
        command.status().is_ok_and(|s| s.success())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_estimates_are_for_1080p_and_av1_only_counts_where_it_opens() {
        let prefs = VideoPrefs { quality: Quality::Standard, codec: Codec::Av1 };
        let info = VideoInfo::new(prefs, false, None);
        assert_eq!((info.width, info.height, info.game_window), (1920, 1080, false));
        // 6.2208 Mbit/s of HEVC and 0.64 of sound
        assert!((info.gb_per_hour.standard - 3.087).abs() < 0.001);
        let av1 = VideoInfo::new(prefs, true, Some((5120, 1440)));
        assert!(av1.game_window);
        // 0.7 x 22.1184 Mbit/s and the sound
        assert!((av1.gb_per_hour.standard - 7.255).abs() < 0.001);
    }

    #[test]
    fn the_size_is_the_newest_recordings_of_that_game() {
        let root = tempfile::tempdir().unwrap();
        let write = |folder: &str, width: u32| {
            let dir = root.path().join("video").join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            let line = format!("<Representation id=\"0\" bandwidth=\"1\" width=\"{width}\" height=\"600\">");
            std::fs::write(dir.join("session.mpd"), line).unwrap();
        };
        write("bg_7_20261227_100000", 800);
        write("bg_7_20261227_110000", 1024);
        write("bg_8_20261227_120000", 640);
        assert_eq!(recorded_size(root.path(), 7), Some((1024, 600)));
        assert_eq!(recorded_size(root.path(), 9), None);
    }
}
