//! How fakeapp's colours go onto its surface: sRGB-encoded in SDR; in HDR10, BT.2020 primaries and PQ with SDR
//! white at the contract's paper white.

use crate::contract::CONTRACT;

pub fn srgb_encode(linear: f32) -> f32 {
    let c = linear.clamp(0.0, 1.0);
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

fn srgb_decode(encoded: f32) -> f32 {
    if encoded <= 0.040_45 { encoded / 12.92 } else { ((encoded + 0.055) / 1.055).powf(2.4) }
}

/// SMPTE ST 2084's inverse EOTF.
pub fn pq_encode(nits: f32) -> f32 {
    let (m1, m2) = (0.159_301_76, 78.84375);
    let (c1, c2, c3) = (0.8359375, 18.851_563, 18.6875);
    let y = (nits / 10_000.0).clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
}

/// Linear BT.709 light relative to SDR white, as HDR10 surface values.
pub fn hdr10(linear: [f32; 3]) -> [f32; 3] {
    let to_2020 = [[0.627404, 0.329283, 0.043313], [0.069097, 0.919540, 0.011362], [0.016391, 0.088013, 0.895595]];
    to_2020.map(|row| {
        let light: f32 = row.iter().zip(linear).map(|(m, c)| m * c).sum();
        pq_encode(light * CONTRACT.video.patches.paper_white_nits)
    })
}

/// A grey of the frame code (an SDR value, 1.0 white) as surface values.
pub fn grey(luma: f32, hdr: bool) -> [f32; 3] {
    if hdr { hdr10([srgb_decode(luma); 3]) } else { [luma; 3] }
}

/// A patch's colour as surface values.
pub fn patch(linear: [f32; 3], hdr: bool) -> [f32; 3] {
    if hdr { hdr10(linear) } else { linear.map(srgb_encode) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_reference_white_is_58_percent_of_pq() {
        // BT.2408: 203 cd/m² is 58 % PQ; 10 000 is the top of the curve
        assert!((pq_encode(203.0) - 0.5807).abs() < 0.001);
        assert!((pq_encode(10_000.0) - 1.0).abs() < 0.001);
    }

    #[test]
    fn greys_stay_grey_in_bt2020() {
        let [r, g, b] = grey(1.0, true);
        assert!((r - g).abs() < 0.001 && (g - b).abs() < 0.001 && (r - 0.5807).abs() < 0.001);
    }

    #[test]
    fn half_light_is_188_in_srgb() {
        assert_eq!((srgb_encode(0.5) * 255.0).round(), 188.0);
    }
}
