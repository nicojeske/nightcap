//! The `codecs` strings of `session.mpd`, built from the codec configuration the muxer put into an init
//! segment (never fixed per codec).

/// The codecs string of the video in `init`, an init segment.
pub fn video_codecs(init: &[u8]) -> Option<String> {
    if let Some(c) = box_payload(init, b"hvcC") {
        return hevc(c);
    }
    if let Some(c) = box_payload(init, b"av1C") {
        let [_, profile_level, flags, ..] = *c else { return None };
        let tier = if flags & 0x80 != 0 { 'H' } else { 'M' };
        let depth = match (flags & 0x40 != 0, flags & 0x20 != 0) {
            (true, true) => 12,
            (true, false) => 10,
            _ => 8,
        };
        return Some(format!("av01.{}.{:02}{tier}.{depth:02}", profile_level >> 5, profile_level & 0x1F));
    }
    let c = box_payload(init, b"avcC")?;
    let [_, profile, constraints, level, ..] = *c else { return None };
    Some(format!("avc1.{profile:02x}{constraints:02x}{level:02x}"))
}

/// The video's width and height, from the visual sample entry of `init`.
pub fn video_size(init: &[u8]) -> Option<(u32, u32)> {
    let entry = [b"hev1", b"av01", b"avc1"].iter().find_map(|kind| box_payload(init, kind))?;
    // 6 reserved bytes, the data reference index and 16 predefined ones come first
    let number = |at: usize| Some(u32::from(u16::from_be_bytes(entry.get(at..at + 2)?.try_into().ok()?)));
    Some((number(24)?, number(26)?))
}

/// The payload of the first box of `kind`, found by its name wherever it sits in the box tree.
fn box_payload<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let at = data.windows(4).position(|w| w == kind)?;
    let size = u32::from_be_bytes(data.get(at.checked_sub(4)?..at)?.try_into().ok()?) as usize;
    data.get(at + 4..(at - 4).checked_add(size)?)
}

fn hevc(c: &[u8]) -> Option<String> {
    let c = c.get(..13)?;
    let space = ["", "A", "B", "C"][usize::from(c[1] >> 6)];
    let tier = if c[1] & 0x20 != 0 { 'H' } else { 'L' };
    let compat = u32::from_be_bytes(c[2..6].try_into().ok()?).reverse_bits();
    let mut out = format!("hev1.{space}{}.{compat:X}.{tier}{}", c[1] & 0x1F, c[12]);
    let constraints = &c[6..12];
    let used = constraints.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    for b in &constraints[..used] {
        out += &format!(".{b:02X}");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box of `kind` holding `payload`, somewhere in an init segment.
    fn init(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = b"\0\0\0\x10ftypisom\0\0\0\0".to_vec();
        v.extend((payload.len() as u32 + 8).to_be_bytes());
        v.extend(kind);
        v.extend(payload);
        v
    }

    /// hvcC: version, profile space/tier/idc, compatibility flags, 6 constraint bytes, level, ...
    fn hvcc(first: u8, compat: u32, constraints: [u8; 6], level: u8) -> Vec<u8> {
        let mut p = vec![1, first];
        p.extend(compat.to_be_bytes());
        p.extend(constraints);
        p.push(level);
        p.extend([0xF0, 0, 0xFC, 0xFD, 0xF8, 0xF8, 0, 0, 0x0F, 0]);
        init(b"hvcC", &p)
    }

    // The examples of docs/format.md
    #[test]
    fn hevc() {
        let c = hvcc(0x01, 0x6000_0000, [0xB0, 0, 0, 0, 0, 0], 123);
        assert_eq!(video_codecs(&c).as_deref(), Some("hev1.1.6.L123.B0"));
    }

    #[test]
    fn hevc_high_tier_profile_space_and_constraint_bytes() {
        // profile space 1 = 'A', high tier, profile 2
        let c = hvcc(0b0110_0010, 0x2000_0000, [0x90, 0, 0x01, 0, 0, 0], 153);
        assert_eq!(video_codecs(&c).as_deref(), Some("hev1.A2.4.H153.90.00.01"));
    }

    #[test]
    fn av1() {
        // av1C: marker/version, profile 0 and level 9, tier 0 high_bitdepth 0, ...
        let c = init(b"av1C", &[0x81, 9, 0x0C, 0]);
        assert_eq!(video_codecs(&c).as_deref(), Some("av01.0.09M.08"));
        let c = init(b"av1C", &[0x81, 9, 0xCC, 0]); // high tier, 10 bit
        assert_eq!(video_codecs(&c).as_deref(), Some("av01.0.09H.10"));
    }

    #[test]
    fn h264() {
        let c = init(b"avcC", &[1, 0x64, 0x00, 0x2A, 0xFF]);
        assert_eq!(video_codecs(&c).as_deref(), Some("avc1.64002a"));
    }

    #[test]
    fn the_videos_size_is_in_its_sample_entry() {
        let mut entry = vec![0; 24];
        entry.extend(1920u16.to_be_bytes());
        entry.extend(1080u16.to_be_bytes());
        assert_eq!(video_size(&init(b"hev1", &entry)), Some((1920, 1080)));
        assert_eq!(video_size(b"nothing"), None);
    }

    #[test]
    fn no_codec_configuration() {
        assert_eq!(video_codecs(b"\0\0\0\x10ftypisom\0\0\0\0"), None);
        assert_eq!(video_codecs(&init(b"hvcC", &[1, 1])), None);
    }
}
