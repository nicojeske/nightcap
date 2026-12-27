//! The colour math of the GPU pass between a captured frame and the encoder: an HDR picture is tone-mapped to
//! SDR, and every picture becomes BT.709 NV12 in the limited range. NVENC would take RGB, but converts it
//! with BT.601 whatever the stream says (docs/format.md wants BT.709), so the conversion is Nightcap's.
//!
//! The math is written once, for HLSL; the GL pass gets it through a few `#define`s.

/// How a captured picture's values are to be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// sRGB-encoded SDR: converted as it is, no tone mapping.
    Sdr,
    /// HDR10: BT.2020 primaries, PQ.
    Pq,
    /// scRGB: linear, BT.709 primaries, 1.0 = 80 nits.
    Scrgb,
    /// Linear BT.2020, 1.0 = 80 nits.
    Bt2020Linear,
}

impl Source {
    /// From a swapchain's `VkColorSpaceKHR`.
    pub fn from_vulkan(color_space: u32) -> Source {
        match color_space {
            // VK_COLOR_SPACE_HDR10_ST2084_EXT
            1_000_104_008 => Source::Pq,
            // VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT
            1_000_104_002 => Source::Scrgb,
            // VK_COLOR_SPACE_BT2020_LINEAR_EXT
            1_000_104_007 => Source::Bt2020Linear,
            _ => Source::Sdr,
        }
    }

    /// The shader's `mode`.
    pub fn mode(self) -> i32 {
        match self {
            Source::Sdr => 0,
            Source::Pq => 1,
            Source::Scrgb => 2,
            Source::Bt2020Linear => 3,
        }
    }
}

/// HDR's reference white (BT.2408), where nothing says what the display's is.
pub const PAPER_WHITE_NITS: f32 = 203.0;

/// `to_sdr(value, mode, paper_white_nits)` gives the sRGB-encoded SDR picture of a captured value; `luma` and
/// `chroma` turn that into BT.709 limited-range Y'CbCr. Brightness up to 0.75 of paper white passes
/// unchanged; above, it rolls off towards white, keeping the hue, so highlights stay apart from paper white.
pub const SHADER: &str = r#"
float3 pq_to_nits(float3 e) {
    float3 p = pow(max(e, float3(0.0, 0.0, 0.0)), float3(1.0, 1.0, 1.0) / 78.84375);
    float3 n = max(p - 0.8359375, float3(0.0, 0.0, 0.0)) / (18.8515625 - 18.6875 * p);
    return 10000.0 * pow(n, float3(1.0, 1.0, 1.0) / 0.1593017578125);
}
float3 bt2020_to_bt709(float3 c) {
    return float3(dot(c, float3(1.660491, -0.587641, -0.072850)),
                  dot(c, float3(-0.124550, 1.132900, -0.008349)),
                  dot(c, float3(-0.018151, -0.100579, 1.118730)));
}
float3 tone_map(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.75) return c;
    float t = (peak - 0.75) / 0.25;
    return c * ((0.75 + 0.25 * t / (1.0 + t)) / peak);
}
float3 srgb_encode(float3 c) {
    float3 curve = 1.055 * pow(c, float3(1.0, 1.0, 1.0) / 2.4) - 0.055;
    return lerp(curve, c * 12.92, step(c, float3(0.0031308, 0.0031308, 0.0031308)));
}
float3 to_sdr(float3 value, int mode, float paper_white_nits) {
    if (mode == 0) return saturate(value);
    float3 nits = mode == 1 ? pq_to_nits(value) : value * 80.0;
    float3 linear_light = nits / paper_white_nits;
    if (mode != 2) linear_light = bt2020_to_bt709(linear_light);
    return srgb_encode(saturate(tone_map(max(linear_light, float3(0.0, 0.0, 0.0)))));
}
float luma(float3 c) {
    return (16.0 + 219.0 * dot(c, float3(0.2126, 0.7152, 0.0722))) / 255.0;
}
float2 chroma(float3 c) {
    float y = dot(c, float3(0.2126, 0.7152, 0.0722));
    return (float2(128.0, 128.0) + 224.0 * float2((c.b - y) / 1.8556, (c.r - y) / 1.5748)) / 255.0;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swapchains_colour_space_says_how_to_read_it() {
        // the values of vulkan_core.h
        assert_eq!(Source::from_vulkan(0), Source::Sdr);
        assert_eq!(Source::from_vulkan(1_000_104_008), Source::Pq);
        assert_eq!(Source::from_vulkan(1_000_104_002), Source::Scrgb);
    }
}
