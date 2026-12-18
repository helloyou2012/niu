//! DEC Sixel decoder (the body of `DCS P1;P2;P3 q … ST`).

use crate::images::{ImageData, MAX_DIM, MAX_PIXELS};

const VT340: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (20, 20, 80),
    (80, 13, 13),
    (20, 80, 20),
    (80, 20, 80),
    (20, 80, 80),
    (80, 80, 20),
    (53, 53, 53),
    (26, 26, 26),
    (33, 33, 60),
    (60, 26, 26),
    (33, 60, 33),
    (60, 33, 60),
    (33, 60, 60),
    (60, 60, 33),
    (80, 80, 80),
];

fn pct(v: u32) -> u8 {
    ((v.min(100) * 255 + 50) / 100) as u8
}

fn hls_to_rgb(h: u32, l: u32, s: u32) -> (u8, u8, u8) {
    // DEC hue 0 is blue; shift to the usual red-based wheel.
    let h = ((h % 360) + 240) % 360;
    let (l, s) = (l.min(100) as f32 / 100.0, s.min(100) as f32 / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h as f32 / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let f = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (f(r1), f(g1), f(b1))
}

fn palette() -> Vec<(u8, u8, u8)> {
    let mut p = vec![(0u8, 0u8, 0u8); 256];
    for (i, (r, g, b)) in VT340.iter().enumerate() {
        p[i] = (pct(*r as u32), pct(*g as u32), pct(*b as u32));
    }
    p
}

/// Parses a decimal number list starting at `i`; returns the values and the new index.
fn params(data: &[u8], mut i: usize) -> (Vec<u32>, usize) {
    let mut out = Vec::new();
    let mut cur: Option<u32> = None;
    while i < data.len() {
        match data[i] {
            b'0'..=b'9' => cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add((data[i] - b'0') as u32)),
            b';' => {
                out.push(cur.take().unwrap_or(0));
            }
            _ => break,
        }
        i += 1;
    }
    if let Some(v) = cur {
        out.push(v);
    }
    (out, i)
}

/// Decodes sixel data (everything after the `q`). Unset pixels are transparent.
pub fn decode(data: &[u8]) -> Result<ImageData, &'static str> {
    // Pass 1: dimensions.
    let (mut w, mut h) = (0u32, 0u32);
    {
        let (mut x, mut band) = (0u32, 0u32);
        let mut any = false;
        let mut i = 0;
        while i < data.len() {
            match data[i] {
                b'"' => {
                    let (p, ni) = params(data, i + 1);
                    if p.len() >= 4 {
                        w = w.max(p[2]);
                        h = h.max(p[3]);
                    }
                    i = ni;
                    continue;
                }
                b'#' => {
                    let (_, ni) = params(data, i + 1);
                    i = ni;
                    continue;
                }
                b'!' => {
                    let (p, ni) = params(data, i + 1);
                    let n = p.first().copied().unwrap_or(1).max(1);
                    if ni < data.len() && (63..=126).contains(&data[ni]) {
                        x = x.saturating_add(n);
                        w = w.max(x);
                        any = true;
                        h = h.max(band * 6 + 6);
                        i = ni + 1;
                    } else {
                        i = ni;
                    }
                    continue;
                }
                b'$' => x = 0,
                b'-' => {
                    x = 0;
                    band += 1;
                }
                63..=126 => {
                    x = x.saturating_add(1);
                    w = w.max(x);
                    any = true;
                    h = h.max(band * 6 + 6);
                }
                _ => {}
            }
            if w > MAX_DIM || h > MAX_DIM {
                return Err("sixel image too large");
            }
            i += 1;
        }
        if !any {
            return Err("empty sixel image");
        }
    }
    if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_PIXELS {
        return Err("sixel image too large");
    }

    // Pass 2: paint.
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut pal = palette();
    let mut color = 0usize;
    let (mut x, mut band) = (0u32, 0u32);
    let mut i = 0;
    let paint = |x: u32, band: u32, bits: u8, color: (u8, u8, u8), rgba: &mut Vec<u8>| {
        for bit in 0..6u32 {
            if bits & (1 << bit) != 0 {
                let y = band * 6 + bit;
                if x < w && y < h {
                    let o = ((y * w + x) * 4) as usize;
                    rgba[o..o + 4].copy_from_slice(&[color.0, color.1, color.2, 255]);
                }
            }
        }
    };
    while i < data.len() {
        match data[i] {
            b'"' => {
                let (_, ni) = params(data, i + 1);
                i = ni;
                continue;
            }
            b'#' => {
                let (p, ni) = params(data, i + 1);
                if let Some(&n) = p.first() {
                    let n = (n as usize).min(255);
                    if p.len() >= 5 {
                        pal[n] = match p[1] {
                            1 => hls_to_rgb(p[2], p[3], p[4]),
                            _ => (pct(p[2]), pct(p[3]), pct(p[4])),
                        };
                    }
                    color = n;
                }
                i = ni;
                continue;
            }
            b'!' => {
                let (p, ni) = params(data, i + 1);
                let n = p.first().copied().unwrap_or(1).max(1);
                if ni < data.len() && (63..=126).contains(&data[ni]) {
                    let bits = data[ni] - 63;
                    for k in 0..n {
                        paint(x + k, band, bits, pal[color], &mut rgba);
                    }
                    x = x.saturating_add(n);
                    i = ni + 1;
                } else {
                    i = ni;
                }
                continue;
            }
            b'$' => x = 0,
            b'-' => {
                x = 0;
                band += 1;
            }
            c @ 63..=126 => {
                paint(x, band, c - 63, pal[color], &mut rgba);
                x += 1;
            }
            _ => {}
        }
        i += 1;
    }
    ImageData::new(w, h, rgba).ok_or("invalid sixel dimensions")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &ImageData, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * img.width + x) * 4) as usize;
        [img.rgba[o], img.rgba[o + 1], img.rgba[o + 2], img.rgba[o + 3]]
    }

    #[test]
    fn single_red_column_of_six_pixels() {
        // define color 1 = red, select it, draw '~' (all six bits) once
        let img = decode(b"#1;2;100;0;0#1~").unwrap();
        assert_eq!((img.width, img.height), (1, 6));
        for y in 0..6 {
            assert_eq!(px(&img, 0, y), [255, 0, 0, 255], "y={y}");
        }
    }

    #[test]
    fn repeat_bits_and_unset_pixels_are_transparent() {
        // '@' = bit 0 only (top pixel); repeat 3 times
        let img = decode(b"#2;2;0;100;0#2!3@").unwrap();
        assert_eq!((img.width, img.height), (3, 6));
        assert_eq!(px(&img, 2, 0), [0, 255, 0, 255]);
        assert_eq!(px(&img, 2, 1)[3], 0, "unset bit stays transparent");
    }

    #[test]
    fn new_line_starts_a_second_band_and_dollar_overpaints() {
        // band 0: red '~', CR, blue '~' on top of it? '$' returns to x=0 in the same band.
        let img = decode(b"#1;2;100;0;0#2;2;0;0;100#1~$#2~-#1~").unwrap();
        assert_eq!((img.width, img.height), (1, 12));
        assert_eq!(px(&img, 0, 0), [0, 0, 255, 255], "second colour overwrote the first");
        assert_eq!(px(&img, 0, 6), [255, 0, 0, 255], "band 1");
    }

    #[test]
    fn raster_attributes_set_minimum_size() {
        let img = decode(b"\"1;1;10;12#0~").unwrap();
        assert_eq!((img.width, img.height), (10, 12));
    }

    #[test]
    fn hls_colour_and_rejects_empty() {
        // HLS pure red in DEC hue is 120deg
        let img = decode(b"#3;1;120;50;100#3~").unwrap();
        let p = px(&img, 0, 0);
        assert!(p[0] > 240 && p[1] < 15 && p[2] < 15, "{p:?}");
        assert!(decode(b"#1;2;1;2;3").is_err());
    }
}
