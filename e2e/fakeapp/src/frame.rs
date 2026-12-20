//! What the game role draws: a list of grey rectangles on black, in frame-relative units
//! (0..1, y down), drawn the same way by the GPU and by the CPU rasterizer used in tests and
//! `fakeapp frame`.
use crate::contract::{self, CONTRACT};

#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub luma: f32,
}

fn cell(col: f32, row: f32, cols: f32, rows: f32, luma: f32) -> Rect {
    let [gc, gr] = CONTRACT.video.grid.map(|v| v as f32);
    Rect { x0: col / gc, y0: row / gr, x1: (col + cols) / gc, y1: (row + rows) / gr, luma }
}

/// Everything drawn for one frame, the background excluded (it is black).
pub fn layout(frame: u32, time_ms: u64) -> Vec<Rect> {
    let v = &CONTRACT.video;
    let [cols, _] = v.grid;
    let mut out = Vec::with_capacity(200);

    for c in (0..cols).step_by(2) {
        out.push(cell(c as f32, v.calibration.row as f32, 1.0, 1.0, v.white));
    }
    let bits = contract::payload(frame, time_ms);
    for i in 0..64u32 {
        if bits >> (63 - i) & 1 == 1 {
            let row = v.payload.rows[(i / cols) as usize];
            out.push(cell((i % cols) as f32, row as f32, 1.0, 1.0, v.white));
        }
    }
    if contract::tone_on(CONTRACT.role("game"), time_ms as f64) {
        let [c0, r0, c1, r1] = v.flash.cells.map(|x| x as f32);
        out.push(cell(c0, r0, c1 - c0, r1 - r0, v.white));
    }
    out.push(cell((frame % cols) as f32, v.sweep.row as f32, 1.0, 1.0, v.white));

    let (h, m, s, ms) = (time_ms / 3_600_000, time_ms / 60_000 % 60, time_ms / 1000 % 60, time_ms % 1000);
    text(&mut out, &format!("{h:02}:{m:02}:{s:02}.{ms:03}"), 5.0, 4.5, 3.0);
    text(&mut out, &frame.to_string(), 5.0, 9.5, 3.0);
    out
}

/// Seven-segment text starting at cell (col, row), `height` cells tall.
fn text(out: &mut Vec<Rect>, s: &str, col: f32, row: f32, height: f32) {
    let luma = CONTRACT.video.text;
    let (w, t) = (height * 0.45, height * 0.1); // digit width, stroke
    let mut x = col;
    for ch in s.chars() {
        let mut seg = |x0: f32, y0: f32, x1: f32, y1: f32| out.push(cell(x + x0, row + y0, x1 - x0, y1 - y0, luma));
        match ch {
            ':' => {
                seg(0.0, height * 0.25, t, height * 0.25 + t);
                seg(0.0, height * 0.7, t, height * 0.7 + t);
                x += t * 3.0;
            }
            '.' => {
                seg(0.0, height - t, t, height);
                x += t * 3.0;
            }
            d => {
                // a b c d e f g, Abcdefg order
                const SEGS: [u8; 10] = [0x7E, 0x30, 0x6D, 0x79, 0x33, 0x5B, 0x5F, 0x70, 0x7F, 0x7B];
                let on = SEGS[d.to_digit(10).unwrap_or(8) as usize];
                let mid = height / 2.0;
                let bars: [(f32, f32, f32, f32); 7] = [
                    (0.0, 0.0, w, t),                       // a: top
                    (w - t, 0.0, w, mid),                   // b: top right
                    (w - t, mid, w, height),                // c: bottom right
                    (0.0, height - t, w, height),           // d: bottom
                    (0.0, mid, t, height),                  // e: bottom left
                    (0.0, 0.0, t, mid),                     // f: top left
                    (0.0, mid - t / 2.0, w, mid + t / 2.0), // g: middle
                ];
                for (i, b) in bars.iter().enumerate() {
                    if on >> (6 - i) & 1 == 1 {
                        seg(b.0, b.1, b.2, b.3);
                    }
                }
                x += w + t * 2.5;
            }
        }
    }
}

/// Rasterizes rects into a `w`x`h` 8-bit grey image: a pixel is filled when its centre lies
/// in the rect, which is also the GPU's rule.
pub fn rasterize(rects: &[Rect], w: u32, h: u32) -> Vec<u8> {
    let mut img = vec![(CONTRACT.video.black * 255.0).round() as u8; (w * h) as usize];
    for r in rects {
        let span = |a: f32, b: f32, n: u32| {
            let lo = (a * n as f32 - 0.5).ceil().max(0.0) as u32;
            let hi = (b * n as f32 - 0.5).ceil().clamp(0.0, n as f32) as u32;
            lo..hi
        };
        let v = (r.luma * 255.0).round() as u8;
        for y in span(r.y0, r.y1, h) {
            img[(y * w) as usize..][span(r.x0, r.x1, w).start as usize..span(r.x0, r.x1, w).end as usize].fill(v);
        }
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A decoder written from the contract alone, as the e2e harness does.
    fn decode(img: &[u8], w: u32, h: u32) -> Option<(u32, u32)> {
        let [cols, rows] = CONTRACT.video.grid;
        let mean = |c: u32, r: u32| {
            let (cw, ch) = (w as f32 / cols as f32, h as f32 / rows as f32);
            let (x0, x1) = (((c as f32 + 0.25) * cw) as u32, ((c as f32 + 0.75) * cw) as u32);
            let (y0, y1) = (((r as f32 + 0.25) * ch) as u32, ((r as f32 + 0.75) * ch) as u32);
            let mut sum = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += img[(y * w + x) as usize] as u64;
                }
            }
            sum as f32 / ((x1 - x0) * (y1 - y0)) as f32
        };
        let cal = CONTRACT.video.calibration.row;
        let white: f32 = (0..cols).step_by(2).map(|c| mean(c, cal)).sum::<f32>() / (cols / 2) as f32;
        let black: f32 = (1..cols).step_by(2).map(|c| mean(c, cal)).sum::<f32>() / (cols / 2) as f32;
        let thr = (white + black) / 2.0;
        let mut bits = 0u64;
        for i in 0..64 {
            let row = CONTRACT.video.payload.rows[(i / cols) as usize];
            bits = bits << 1 | u64::from(mean(i % cols, row) > thr);
        }
        let bytes = bits.to_be_bytes();
        (contract::crc8(&bytes[..7]) == bytes[7]).then_some(((bits >> 32) as u32, (bits >> 8) as u32 & 0xff_ffff))
    }

    #[test]
    fn frames_decode_at_several_sizes() {
        for (w, h) in [(2560, 1440), (1920, 1080), (640, 360), (800, 600)] {
            for (f, t) in [(0, 0), (1, 4), (12345, 51_440), (u32::MAX, (1 << 24) + 77)] {
                let img = rasterize(&layout(f, t), w, h);
                assert_eq!(decode(&img, w, h), Some((f, (t & 0xff_ffff) as u32)), "{w}x{h} frame {f}");
            }
        }
    }

    #[test]
    fn flash_follows_the_game_tone() {
        let v = &CONTRACT.video;
        let [c0, r0, ..] = v.flash.cells;
        let lit = |t| {
            let img = rasterize(&layout(0, t), 320, 180);
            img[((r0 * 10 + 5) * 320 + c0 * 10 + 5) as usize] > 128
        };
        assert!(lit(10));
        assert!(!lit(400));
    }
}
