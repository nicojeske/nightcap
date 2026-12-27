//! `session.mpd`, which Nightcap writes itself in the shape of Steam's.

use std::fmt::Write;

/// A chunk's length (`docs/format.md`).
pub const CHUNK_MS: u64 = 3000;
/// A Track's bit rate.
pub const TRACK_BITRATE: u64 = 128_000;

pub struct VideoRepresentation {
    pub codecs: String,
    /// The video's target bit rate.
    pub bandwidth: u64,
    pub width: u32,
    pub height: u32,
}

/// What `session.mpd` says: the footage on disk.
pub struct Manifest {
    /// The number of the first chunk on disk.
    pub start_number: u32,
    /// The length of the footage on disk.
    pub duration_ms: u64,
    pub video: VideoRepresentation,
}

impl Manifest {
    /// Reads back a `session.mpd` of ours.
    pub fn parse(text: &str) -> Option<Manifest> {
        // the video's Representation comes first, so its attributes are the first of their names
        let value = |name: &str| text.split_once(&format!(" {name}=\""))?.1.split_once('"').map(|v| v.0);
        let number = |name: &str| value(name)?.parse::<u64>().ok();
        let video = VideoRepresentation {
            codecs: value("codecs")?.to_string(),
            bandwidth: number("bandwidth")?,
            width: u32::try_from(number("width")?).ok()?,
            height: u32::try_from(number("height")?).ok()?,
        };
        Some(Manifest {
            start_number: u32::try_from(number("startNumber")?).ok()?,
            duration_ms: parse_duration(value("mediaPresentationDuration")?)?,
            video,
        })
    }

    pub fn render(&self) -> String {
        let start = iso_duration(u64::from(self.start_number - 1) * CHUNK_MS);
        let v = &self.video;
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <MPD xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
             xmlns:xlink=\"http://www.w3.org/1999/xlink\" xsi:schemaLocation=\"urn:mpeg:DASH:schema:MPD:2011 \
             http://standards.iso.org/ittf/PubliclyAvailableStandards/MPEG-DASH_schema_files/DASH-MPD.xsd\" \
             profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" type=\"static\"",
        );
        // writing to a String can't fail
        let _ = writeln!(
            s,
            " mediaPresentationDuration=\"{}\" maxSegmentDuration=\"PT3.0S\" minBufferTime=\"PT6.0S\">\n\
             \x20   <Period id=\"0\" start=\"{start}\">",
            iso_duration(self.duration_ms)
        );
        let template = format!(
            "<SegmentTemplate timescale=\"1000000\" duration=\"3000000\" initialization=\"init-stream$RepresentationID$.m4s\" \
             media=\"chunk-stream$RepresentationID$-$Number%05d$.m4s\" startNumber=\"{}\"/>",
            self.start_number
        );
        for id in 0..6 {
            let video = id == 0;
            let _ = write!(
                s,
                "        <AdaptationSet id=\"{id}\" contentType=\"{}\" startWithSAP=\"1\" segmentAlignment=\"true\" \
                 bitstreamSwitching=\"true\"",
                if video { "video" } else { "audio" }
            );
            if video {
                let _ = writeln!(
                    s,
                    " maxWidth=\"{w}\" maxHeight=\"{h}\">\n            <Representation id=\"0\" mimeType=\"video/mp4\" \
                     codecs=\"{}\" bandwidth=\"{}\" width=\"{w}\" height=\"{h}\">",
                    v.codecs,
                    v.bandwidth,
                    w = v.width,
                    h = v.height
                );
            } else {
                let _ = writeln!(
                    s,
                    ">\n            <Representation id=\"{id}\" mimeType=\"audio/mp4\" codecs=\"mp4a.40.2\" \
                     bandwidth=\"{TRACK_BITRATE}\" audioSamplingRate=\"48000\">\n                \
                     <AudioChannelConfiguration schemeIdUri=\"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" value=\"2\"/>"
                );
            }
            let _ = writeln!(s, "                {template}\n            </Representation>\n        </AdaptationSet>");
        }
        s.push_str("    </Period>\n</MPD>\n");
        s
    }
}

/// An ISO 8601 duration to the millisecond, as Steam writes it: `PT1H19M2.253S`.
pub fn iso_duration(ms: u64) -> String {
    let (h, m, s) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    let mut frac = format!("{:03}", ms % 1000);
    while frac.len() > 1 && frac.ends_with('0') {
        frac.pop();
    }
    let mut out = String::from("PT");
    if h > 0 {
        let _ = write!(out, "{h}H");
    }
    if h > 0 || m > 0 {
        let _ = write!(out, "{m}M");
    }
    let _ = write!(out, "{s}.{frac}S");
    out
}

/// Where the footage a `session.mpd` of ours describes ends, in milliseconds since the Recording's start.
pub fn footage_end_ms(manifest: &str) -> Option<u64> {
    let value = |after: &str| {
        let rest = &manifest[manifest.find(after)? + after.len()..];
        parse_duration(&rest[..rest.find('"')?])
    };
    Some(value("<Period id=\"0\" start=\"")? + value("mediaPresentationDuration=\"")?)
}

fn parse_duration(text: &str) -> Option<u64> {
    let mut rest = text.strip_prefix("PT")?;
    let mut ms = 0.0;
    for (unit, scale) in [('H', 3_600_000.0), ('M', 60_000.0), ('S', 1000.0)] {
        if let Some((number, after)) = rest.split_once(unit) {
            ms += number.parse::<f64>().ok()? * scale;
            rest = after;
        }
    }
    rest.is_empty().then_some(ms.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_footages_end_is_read_back_from_the_manifest() {
        let video = VideoRepresentation { codecs: String::new(), bandwidth: 1, width: 1, height: 1 };
        for (start_number, duration_ms) in [(1, 5500), (2, 2500), (1, 4_742_253)] {
            let manifest = Manifest {
                start_number,
                duration_ms,
                video: VideoRepresentation { codecs: video.codecs.clone(), ..video },
            };
            let expected = u64::from(start_number - 1) * CHUNK_MS + duration_ms;
            assert_eq!(footage_end_ms(&manifest.render()), Some(expected));
        }
        assert_eq!(footage_end_ms("<MPD/>"), None);
    }
    use crate::recording::test_contract::example;

    #[test]
    fn a_manifest_of_ours_is_read_back() {
        let m = Manifest { start_number: 3, duration_ms: 7_250, ..example_manifest() };
        let read = Manifest::parse(&m.render()).unwrap();
        assert_eq!((read.start_number, read.duration_ms), (3, 7_250));
        let v = read.video;
        assert_eq!((v.codecs.as_str(), v.bandwidth, v.width, v.height), ("hev1.1.6.L123.B0", 6_220_800, 1920, 1080));
        assert!(Manifest::parse("<MPD/>").is_none());
    }

    /// XML compared as XML for our purposes: whitespace between tags doesn't matter.
    fn normal(xml: &str) -> String {
        xml.split_whitespace().collect::<Vec<_>>().join(" ").replace("> <", "><")
    }

    /// The example's AdaptationSets 2 to 5 are written as a comment: the same as 1 with their own ids.
    fn contract_mpd() -> String {
        let mpd = example("`session.mpd`", "xml");
        let one = &mpd[mpd.find("<AdaptationSet id=\"1\"").unwrap()..];
        let one = &one[..one.find("</AdaptationSet>").unwrap() + "</AdaptationSet>".len()];
        let rest: String = (2..6)
            .map(|k| {
                one.replace("AdaptationSet id=\"1\"", &format!("AdaptationSet id=\"{k}\""))
                    .replace("Representation id=\"1\"", &format!("Representation id=\"{k}\""))
            })
            .collect();
        let comment = mpd.find("<!--").unwrap();
        let after = mpd[comment..].find("-->").unwrap() + comment + 3;
        format!("{}{rest}{}", &mpd[..comment], &mpd[after..])
    }

    fn example_manifest() -> Manifest {
        Manifest {
            start_number: 1,
            duration_ms: 5500,
            video: VideoRepresentation {
                codecs: "hev1.1.6.L123.B0".into(),
                bandwidth: 6_220_800,
                width: 1920,
                height: 1080,
            },
        }
    }

    #[test]
    fn writes_the_contracts_example() {
        assert_eq!(normal(&example_manifest().render()), normal(&contract_mpd()));
    }

    #[test]
    fn a_trimmed_recording_starts_later() {
        let m = Manifest { start_number: 2, duration_ms: 2500, ..example_manifest() }.render();
        assert_eq!(m.matches("startNumber=\"2\"").count(), 6);
        assert!(m.contains("<Period id=\"0\" start=\"PT3.0S\">"));
        assert!(m.contains("mediaPresentationDuration=\"PT2.5S\""));
    }

    #[test]
    fn durations_are_iso_8601_to_the_millisecond() {
        assert_eq!(iso_duration(4_742_253), "PT1H19M2.253S");
        assert_eq!(iso_duration(5500), "PT5.5S");
        assert_eq!(iso_duration(3000), "PT3.0S");
        assert_eq!(iso_duration(0), "PT0.0S");
        assert_eq!(iso_duration(60_000), "PT1M0.0S");
        assert_eq!(iso_duration(3_600_050), "PT1H0M0.05S");
    }
}
