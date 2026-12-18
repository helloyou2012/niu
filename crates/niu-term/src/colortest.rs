//! A self-contained ANSI feature test pattern (`niu-terminal --color-test`).
//!
//! The output is plain escape sequences, so it can also be piped into any other terminal to
//! compare rendering.

use std::fmt::Write;

pub fn render() -> String {
    let mut o = String::new();
    let _ = writeln!(o, "\x1b[1mniu-terminal color test\x1b[0m\n");

    let _ = writeln!(o, "Standard 16 colors:");
    for base in [40, 100] {
        for i in 0..8 {
            let _ = write!(o, "\x1b[{}m  \x1b[0m", base + i);
        }
        o.push('\n');
    }

    let _ = writeln!(o, "\n256-color cube:");
    for row in 0..6 {
        for c in 16 + row * 36..16 + (row + 1) * 36 {
            let _ = write!(o, "\x1b[48;5;{c}m \x1b[0m");
        }
        o.push('\n');
    }
    let _ = writeln!(o, "Grayscale ramp:");
    for c in 232..256 {
        let _ = write!(o, "\x1b[48;5;{c}m  \x1b[0m");
    }
    o.push('\n');

    let _ = writeln!(o, "\n24-bit gradient (semicolon and colon forms):");
    for x in 0..64u32 {
        let r = 255 - x * 255 / 63;
        let g = x * 510 / 63;
        let g = if g > 255 { 510 - g } else { g };
        let b = x * 255 / 63;
        let _ = write!(o, "\x1b[48;2;{r};{g};{b}m \x1b[0m");
    }
    o.push('\n');
    for x in 0..64u32 {
        let v = x * 255 / 63;
        let _ = write!(o, "\x1b[48:2::{v}:{v}:{v}m \x1b[0m");
    }
    o.push('\n');

    let _ = writeln!(o, "\nAttributes:");
    let attrs: &[(&str, &str)] = &[
        ("bold", "1"),
        ("faint", "2"),
        ("italic", "3"),
        ("underline", "4"),
        ("double underline", "4:2"),
        ("curly underline", "4:3"),
        ("dotted underline", "4:4"),
        ("dashed underline", "4:5"),
        ("inverse", "7"),
        ("hidden", "8"),
        ("strikethrough", "9"),
    ];
    for (name, code) in attrs {
        let _ = write!(o, "\x1b[{code}m{name}\x1b[0m  ");
    }
    o.push('\n');
    let _ = writeln!(o, "\x1b[4:3m\x1b[58;2;255;80;80mcolored curly underline\x1b[0m  \x1b[4m\x1b[58;5;39m256-color underline\x1b[0m");
    let _ = writeln!(o, "\x1b[1;31mbold red\x1b[0m \x1b[3;32mitalic green\x1b[0m \x1b[2;34mfaint blue\x1b[0m \x1b[9;33mstruck yellow\x1b[0m");
    let _ = writeln!(o, "\x1b[38;5;196;48;5;21mred on blue (256)\x1b[0m  \x1b[38;2;255;200;0;48;2;40;40;90mgold on navy (24-bit)\x1b[0m");

    let _ = writeln!(o, "\nHyperlink (OSC 8): \x1b]8;;https://example.com\x1b\\example.com\x1b]8;;\x1b\\");
    let _ = writeln!(o, "Wide / emoji / combining: 中文字符 日本語 😀 e\u{301}");
    let _ = writeln!(o, "Low-contrast sample (see terminal.minimum_contrast): \x1b[38;5;17;40mdark blue on black\x1b[0m");
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TermSize;
    use crate::snapshot::{build_snapshot, Highlights, RenderOptions, UnderlineKind};
    use crate::theme::Theme;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn pattern_renders_every_feature() {
        let mut term = Term::new(Config::default(), &TermSize::new(200, 80), VoidListener);
        let mut p: Processor = Processor::new();
        p.advance(&mut term, render().replace('\n', "\r\n").as_bytes());
        let snap = build_snapshot(&term, &Theme::default(), RenderOptions::default(), Highlights::default());
        let all_runs: Vec<_> = snap.lines.iter().flat_map(|l| l.runs.iter()).collect();
        for want in [
            UnderlineKind::Single,
            UnderlineKind::Double,
            UnderlineKind::Curly,
            UnderlineKind::Dotted,
            UnderlineKind::Dashed,
        ] {
            assert!(all_runs.iter().any(|r| r.underline == want), "missing {want:?}");
        }
        assert!(all_runs.iter().any(|r| r.bold && r.text.contains("bold")));
        assert!(all_runs.iter().any(|r| r.italic));
        assert!(all_runs.iter().any(|r| r.strikeout));
        assert!(all_runs.iter().any(|r| r.link), "OSC 8 link run");
        assert!(all_runs.iter().any(|r| r.wide), "wide glyph run");
        // 256 + truecolor backgrounds were produced
        let bg_count: usize = snap.lines.iter().map(|l| l.bgs.len()).sum();
        assert!(bg_count > 100, "bg spans: {bg_count}");
    }
}
