//! `nightcap.json` and the folder name of a Recording.

use time::{OffsetDateTime, UtcOffset};

/// The format version of `docs/format.md`.
pub const FORMAT: u32 = 1;
/// The six streams of every Recording: stream number, what it holds.
pub const STREAMS: [&str; 6] = ["video", "Mix", "Game", "Mic", "Voice", "Other"];

/// What `nightcap.json` says about a Recording.
#[derive(Clone)]
pub struct Info {
    pub version: String,
    pub appid: u32,
    pub game: String,
    /// The first frame.
    pub start: OffsetDateTime,
    /// The video's target, in bits per second.
    pub video_bitrate: u64,
}

impl Info {
    pub fn new(version: &str, appid: u32, game: &str, start: OffsetDateTime, video_bitrate: u64) -> Self {
        Info { version: version.into(), appid, game: game.into(), start, video_bitrate }
    }

    pub fn to_json(&self) -> String {
        let t = self.start.to_offset(UtcOffset::UTC);
        let streams: serde_json::Map<_, _> =
            STREAMS.iter().enumerate().map(|(k, v)| (k.to_string(), (*v).into())).collect();
        let json = serde_json::json!({
            "format": FORMAT,
            "nightcap": self.version,
            "appid": self.appid,
            "game": self.game,
            "start": format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                t.year(), u8::from(t.month()), t.day(), t.hour(), t.minute(), t.second(), t.millisecond()
            ),
            "streams": streams,
            "videoBitrate": self.video_bitrate,
        });
        format!("{json:#}\n")
    }
}

/// `bg_<appid>_<YYYYMMDD_HHMMSS>`, the UTC time of the first frame with the fraction of a second cut off.
pub fn folder_name(appid: u32, start: OffsetDateTime) -> String {
    let t = start.to_offset(UtcOffset::UTC);
    format!(
        "bg_{appid}_{:04}{:02}{:02}_{:02}{:02}{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::test_contract::example;
    use time::macros::datetime;

    fn example_info() -> Info {
        Info::new("0.1.0", 4_000_001, "Nightcap Fake Game", datetime!(2026-12-27 19:30:05.120 UTC), 6_220_800)
    }

    #[test]
    fn writes_the_contracts_nightcap_json() {
        let ours: serde_json::Value = serde_json::from_str(&example_info().to_json()).unwrap();
        let theirs: serde_json::Value = serde_json::from_str(&example("`nightcap.json`:", "json")).unwrap();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn the_folder_is_named_by_appid_and_utc_second() {
        assert_eq!(folder_name(4_000_001, datetime!(2026-12-27 19:30:05.999 UTC)), "bg_4000001_20261227_193005");
        assert_eq!(folder_name(1, datetime!(2027-01-02 03:04:05 +02:00)), "bg_1_20270102_010405");
    }
}
