//! Color themes and color-index resolution.

use alacritty_terminal::vte::ansi::Rgb;

use crate::config::ThemeConfig;

pub const fn rgb(hex: u32) -> Rgb {
    Rgb { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8 }
}

/// Parses `#rrggbb`, `rrggbb`, `#rgb`.
pub fn parse_hex(s: &str) -> Option<Rgb> {
    let s = s.trim().trim_start_matches('#');
    match s.len() {
        6 => u32::from_str_radix(s, 16).ok().map(rgb),
        3 => {
            let v = u16::from_str_radix(s, 16).ok()?;
            let (r, g, b) = (((v >> 8) & 0xf) as u8, ((v >> 4) & 0xf) as u8, (v & 0xf) as u8);
            Some(Rgb { r: r * 17, g: g * 17, b: b * 17 })
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    pub selection_bg: Rgb,
    pub selection_fg: Option<Rgb>,
    pub match_bg: Rgb,
    pub current_match_bg: Rgb,
    pub ansi: [Rgb; 16],
}

pub const BUILTIN_THEMES: &[&str] = &["niu-dark", "niu-light", "one-dark", "solarized-dark", "dracula"];

impl Default for Theme {
    fn default() -> Self {
        Self::builtin("niu-dark").expect("builtin theme")
    }
}

impl Theme {
    pub fn builtin(name: &str) -> Option<Theme> {
        let t = match name {
            "niu-dark" => Theme {
                name: name.into(),
                foreground: rgb(0xd4d4d4),
                background: rgb(0x1e1e1e),
                cursor: rgb(0xaeafad),
                cursor_text: rgb(0x1e1e1e),
                selection_bg: rgb(0x264f78),
                selection_fg: None,
                match_bg: rgb(0x613214),
                current_match_bg: rgb(0xa8ac32),
                ansi: [
                    rgb(0x000000), rgb(0xcd3131), rgb(0x0dbc79), rgb(0xe5e510),
                    rgb(0x2472c8), rgb(0xbc3fbc), rgb(0x11a8cd), rgb(0xe5e5e5),
                    rgb(0x666666), rgb(0xf14c4c), rgb(0x23d18b), rgb(0xf5f543),
                    rgb(0x3b8eea), rgb(0xd670d6), rgb(0x29b8db), rgb(0xffffff),
                ],
            },
            "niu-light" => Theme {
                name: name.into(),
                foreground: rgb(0x333333),
                background: rgb(0xfafafa),
                cursor: rgb(0x333333),
                cursor_text: rgb(0xfafafa),
                selection_bg: rgb(0xadd6ff),
                selection_fg: None,
                match_bg: rgb(0xf8c9ab),
                current_match_bg: rgb(0xf2d84b),
                ansi: [
                    rgb(0x000000), rgb(0xcd3131), rgb(0x00bc00), rgb(0x949800),
                    rgb(0x0451a5), rgb(0xbc05bc), rgb(0x0598bc), rgb(0x555555),
                    rgb(0x666666), rgb(0xcd3131), rgb(0x14ce14), rgb(0xb5ba00),
                    rgb(0x0451a5), rgb(0xbc05bc), rgb(0x0598bc), rgb(0xa5a5a5),
                ],
            },
            "one-dark" => Theme {
                name: name.into(),
                foreground: rgb(0xabb2bf),
                background: rgb(0x282c34),
                cursor: rgb(0x528bff),
                cursor_text: rgb(0x282c34),
                selection_bg: rgb(0x3e4451),
                selection_fg: None,
                match_bg: rgb(0x42557b),
                current_match_bg: rgb(0x8b6f2f),
                ansi: [
                    rgb(0x282c34), rgb(0xe06c75), rgb(0x98c379), rgb(0xe5c07b),
                    rgb(0x61afef), rgb(0xc678dd), rgb(0x56b6c2), rgb(0xabb2bf),
                    rgb(0x5c6370), rgb(0xe06c75), rgb(0x98c379), rgb(0xe5c07b),
                    rgb(0x61afef), rgb(0xc678dd), rgb(0x56b6c2), rgb(0xffffff),
                ],
            },
            "solarized-dark" => Theme {
                name: name.into(),
                foreground: rgb(0x839496),
                background: rgb(0x002b36),
                cursor: rgb(0x93a1a1),
                cursor_text: rgb(0x002b36),
                selection_bg: rgb(0x073642),
                selection_fg: Some(rgb(0x93a1a1)),
                match_bg: rgb(0x4b4a1f),
                current_match_bg: rgb(0x8f7a00),
                ansi: [
                    rgb(0x073642), rgb(0xdc322f), rgb(0x859900), rgb(0xb58900),
                    rgb(0x268bd2), rgb(0xd33682), rgb(0x2aa198), rgb(0xeee8d5),
                    rgb(0x002b36), rgb(0xcb4b16), rgb(0x586e75), rgb(0x657b83),
                    rgb(0x839496), rgb(0x6c71c4), rgb(0x93a1a1), rgb(0xfdf6e3),
                ],
            },
            "dracula" => Theme {
                name: name.into(),
                foreground: rgb(0xf8f8f2),
                background: rgb(0x282a36),
                cursor: rgb(0xf8f8f2),
                cursor_text: rgb(0x282a36),
                selection_bg: rgb(0x44475a),
                selection_fg: None,
                match_bg: rgb(0x5a4b78),
                current_match_bg: rgb(0xa4863a),
                ansi: [
                    rgb(0x21222c), rgb(0xff5555), rgb(0x50fa7b), rgb(0xf1fa8c),
                    rgb(0xbd93f9), rgb(0xff79c6), rgb(0x8be9fd), rgb(0xf8f8f2),
                    rgb(0x6272a4), rgb(0xff6e6e), rgb(0x69ff94), rgb(0xffffa5),
                    rgb(0xd6acff), rgb(0xff92df), rgb(0xa4ffff), rgb(0xffffff),
                ],
            },
            _ => return None,
        };
        Some(t)
    }

    /// Builds a theme from config. Never fails: invalid values produce warnings.
    pub fn from_config(cfg: &ThemeConfig) -> (Theme, Vec<String>) {
        let mut warnings = Vec::new();
        let mut theme = Theme::builtin(&cfg.name).unwrap_or_else(|| {
            warnings.push(format!(
                "unknown theme `{}` (available: {}); using niu-dark",
                cfg.name,
                BUILTIN_THEMES.join(", ")
            ));
            Theme::default()
        });

        let mut set = |label: &str, value: &Option<String>, slot: &mut Rgb| {
            if let Some(v) = value {
                match parse_hex(v) {
                    Some(c) => *slot = c,
                    None => warnings.push(format!("theme.{label}: invalid color `{v}`")),
                }
            }
        };
        set("foreground", &cfg.foreground, &mut theme.foreground);
        set("background", &cfg.background, &mut theme.background);
        set("cursor", &cfg.cursor, &mut theme.cursor);
        set("selection", &cfg.selection, &mut theme.selection_bg);

        if let Some(list) = &cfg.ansi {
            if list.len() != 16 {
                warnings.push(format!("theme.ansi needs exactly 16 colors, got {}", list.len()));
            } else {
                for (i, v) in list.iter().enumerate() {
                    match parse_hex(v) {
                        Some(c) => theme.ansi[i] = c,
                        None => warnings.push(format!("theme.ansi[{i}]: invalid color `{v}`")),
                    }
                }
            }
        }
        (theme, warnings)
    }

    /// xterm 256-color palette lookup (0..=15 themed, 16..=231 cube, 232..=255 gray ramp).
    pub fn indexed(&self, i: u8) -> Rgb {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let n = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Rgb { r: level(n / 36), g: level((n / 6) % 6), b: level(n % 6) }
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Rgb { r: v, g: v, b: v }
            }
        }
    }

    /// Color for an alacritty color-table index (0..=255 palette, 256 fg, 257 bg, 258 cursor,
    /// 259..=266 dim ansi, 267 bright fg, 268 dim fg). Used for OSC 4/10/11 queries.
    pub fn color_for_index(&self, idx: usize) -> Rgb {
        match idx {
            0..=255 => self.indexed(idx as u8),
            256 | 267 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            259..=266 => dim(self.ansi[idx - 259]),
            268 => dim(self.foreground),
            _ => self.foreground,
        }
    }
}

fn channel_lin(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// WCAG relative luminance.
pub fn luminance(c: Rgb) -> f32 {
    0.2126 * channel_lin(c.r) + 0.7152 * channel_lin(c.g) + 0.0722 * channel_lin(c.b)
}

/// WCAG contrast ratio in `1.0..=21.0`.
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Moves `fg` towards black or white (whichever can reach it) until `ratio` against `bg` is met.
pub fn ensure_contrast(fg: Rgb, bg: Rgb, ratio: f32) -> Rgb {
    if ratio <= 1.0 || contrast_ratio(fg, bg) >= ratio {
        return fg;
    }
    let target = if luminance(bg) > 0.179 { Rgb { r: 0, g: 0, b: 0 } } else { Rgb { r: 255, g: 255, b: 255 } };
    let mix = |t: f32| Rgb {
        r: (fg.r as f32 + (target.r as f32 - fg.r as f32) * t).round() as u8,
        g: (fg.g as f32 + (target.g as f32 - fg.g as f32) * t).round() as u8,
        b: (fg.b as f32 + (target.b as f32 - fg.b as f32) * t).round() as u8,
    };
    // Binary search for the smallest shift that satisfies the ratio.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    if contrast_ratio(mix(1.0), bg) < ratio {
        return mix(1.0);
    }
    for _ in 0..12 {
        let mid = (lo + hi) / 2.0;
        if contrast_ratio(mix(mid), bg) >= ratio { hi = mid } else { lo = mid }
    }
    mix(hi)
}

pub fn dim(c: Rgb) -> Rgb {
    // Same 2/3 factor alacritty uses for DIM.
    let f = |v: u8| ((v as u16 * 2) / 3) as u8;
    Rgb { r: f(c.r), g: f(c.g), b: f(c.b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("#ff8000"), Some(rgb(0xff8000)));
        assert_eq!(parse_hex("f80"), Some(rgb(0xff8800)));
        assert_eq!(parse_hex("#12"), None);
        assert_eq!(parse_hex("zzzzzz"), None);
    }

    #[test]
    fn palette_cube_and_gray() {
        let t = Theme::default();
        assert_eq!(t.indexed(16), rgb(0x000000));
        assert_eq!(t.indexed(231), rgb(0xffffff));
        assert_eq!(t.indexed(196), rgb(0xff0000));
        assert_eq!(t.indexed(232), rgb(0x080808));
        assert_eq!(t.indexed(255), rgb(0xeeeeee));
    }

    #[test]
    fn contrast_math() {
        let (b, w) = (rgb(0x000000), rgb(0xffffff));
        assert!((contrast_ratio(b, w) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(w, w) - 1.0).abs() < 0.001);
        // dark blue on black is unreadable; it must be lifted to the requested ratio
        let fixed = ensure_contrast(rgb(0x000080), b, 4.5);
        assert!(contrast_ratio(fixed, b) >= 4.5 - 0.05, "{fixed:?}");
        // already fine -> untouched; ratio 1.0 -> disabled
        assert_eq!(ensure_contrast(w, b, 4.5), w);
        assert_eq!(ensure_contrast(rgb(0x000080), b, 1.0), rgb(0x000080));
        // on a light background it darkens
        let fixed = ensure_contrast(rgb(0xffff99), w, 4.5);
        assert!(luminance(fixed) < luminance(rgb(0xffff99)));
    }

    #[test]
    fn all_builtins_exist() {
        for n in BUILTIN_THEMES {
            assert!(Theme::builtin(n).is_some(), "{n}");
        }
    }
}
