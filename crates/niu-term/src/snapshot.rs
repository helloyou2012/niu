//! Render-ready snapshot of the visible terminal grid.
//!
//! The snapshot resolves all colors (palette, inverse, dim, selection, search highlights) and
//! merges cells into *runs* so a UI backend only has to paint rectangles and shaped text.
//! Wide (CJK/emoji) characters always form their own run so font-fallback width drift can
//! never push following text off the cell grid.

use std::collections::HashMap;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::Match;
use alacritty_terminal::term::{point_to_viewport, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape as AlacCursorShape, NamedColor, Rgb};

use crate::images::{rgb_to_id, rgb_to_tile, PLACEHOLDER};
use crate::stream::BLINK_MARK;
use crate::theme::{dim, ensure_contrast, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnderlineKind {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    /// First column covered by this run.
    pub col: usize,
    /// Number of grid columns covered (wide chars count 2).
    pub cells: usize,
    pub text: String,
    /// Double-width character (CJK, emoji); the run is exactly one glyph.
    pub wide: bool,
    pub fg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: UnderlineKind,
    pub underline_color: Rgb,
    pub strikeout: bool,
    /// Part of an OSC 8 hyperlink.
    pub link: bool,
    /// SGR 5/6: the UI hides the run during the "off" phase of its blink timer.
    pub blink: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BgSpan {
    pub col: usize,
    pub cells: usize,
    pub color: Rgb,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineSnap {
    pub runs: Vec<TextRun>,
    /// Non-default backgrounds only; the UI paints the theme background first.
    pub bgs: Vec<BgSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorSnap {
    pub col: usize,
    pub row: usize,
    pub shape: CursorShape,
    /// Character under the cursor, for drawing it inverted inside a block cursor.
    pub ch: char,
    pub wide: bool,
    pub color: Rgb,
    pub text_color: Rgb,
}

/// One cell of an inline image (see [`crate::images`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageTile {
    /// Viewport position of the cell.
    pub row: usize,
    pub col: usize,
    /// Placement id (look it up with `Session::image`).
    pub id: u32,
    /// Which tile of the placement this cell shows.
    pub tile_row: u32,
    pub tile_col: u32,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    pub lines: Vec<LineSnap>,
    pub tiles: Vec<ImageTile>,
    pub cursor: Option<CursorSnap>,
    pub foreground: Rgb,
    pub background: Rgb,
    pub display_offset: usize,
    pub history_size: usize,
    pub mode: TermMode,
    pub has_selection: bool,
    /// At least one visible run blinks (the UI only runs its blink timer when true).
    pub has_blink: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions {
    pub bold_is_bright: bool,
    /// WCAG ratio enforced between text and background; `<= 1.0` disables.
    pub min_contrast: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Highlights<'a> {
    pub matches: &'a [Match],
    pub current: Option<usize>,
}

impl Snapshot {
    /// Plain text of a viewport row (tests, accessibility, debugging).
    pub fn line_text(&self, row: usize) -> String {
        let mut s = String::new();
        let mut col = 0usize;
        for run in &self.lines[row].runs {
            while col < run.col {
                s.push(' ');
                col += 1;
            }
            s.push_str(&run.text);
            col = run.col + run.cells;
        }
        s
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Rgb,
    bold: bool,
    italic: bool,
    underline: UnderlineKind,
    underline_color: Rgb,
    strikeout: bool,
    link: bool,
    blink: bool,
}

impl Style {
    fn decorated(&self) -> bool {
        self.underline != UnderlineKind::None || self.strikeout
    }
}

struct RunBuilder {
    col: usize,
    cells: usize,
    pending_spaces: usize,
    text: String,
    wide: bool,
    style: Style,
}

#[derive(Default)]
struct LineBuilder {
    runs: Vec<TextRun>,
    bgs: Vec<BgSpan>,
    cur: Option<RunBuilder>,
}

impl LineBuilder {
    fn flush(&mut self) {
        if let Some(r) = self.cur.take() {
            if r.text.is_empty() {
                return;
            }
            self.runs.push(TextRun {
                col: r.col,
                cells: r.cells,
                text: r.text,
                wide: r.wide,
                fg: r.style.fg,
                bold: r.style.bold,
                italic: r.style.italic,
                underline: r.style.underline,
                underline_color: r.style.underline_color,
                strikeout: r.style.strikeout,
                link: r.style.link,
                blink: r.style.blink,
            });
        }
    }

    fn push_bg(&mut self, col: usize, cells: usize, color: Rgb) {
        if let Some(last) = self.bgs.last_mut() {
            if last.color == color && last.col + last.cells == col {
                last.cells += cells;
                return;
            }
        }
        self.bgs.push(BgSpan { col, cells, color });
    }

    fn push_blank(&mut self, col: usize, style: Style) {
        let contiguous = matches!(&self.cur, Some(r) if col == r.col + r.cells + r.pending_spaces);
        if style.decorated() {
            // Underlined/struck blanks are visible: they must live inside a run.
            match &mut self.cur {
                Some(r) if contiguous && r.style == style => {
                    r.text.push(' ');
                    r.cells += 1;
                }
                _ => {
                    self.flush();
                    self.cur = Some(RunBuilder { col, cells: 1, pending_spaces: 0, text: " ".into(), wide: false, style });
                }
            }
        } else {
            // Plain blanks only keep an undecorated run contiguous; trailing ones are dropped.
            match &mut self.cur {
                Some(r) if contiguous && !r.style.decorated() => r.pending_spaces += 1,
                _ => self.flush(),
            }
        }
    }

    fn push_char(&mut self, col: usize, width: usize, ch: char, zerowidth: Option<&[char]>, style: Style) {
        let wide = width > 1;
        let contiguous = matches!(&self.cur, Some(r) if col == r.col + r.cells + r.pending_spaces);
        let same_style = matches!(&self.cur, Some(r) if r.style == style);
        if wide || !contiguous || !same_style {
            self.flush();
        }
        let r = self.cur.get_or_insert_with(|| RunBuilder {
            col,
            cells: 0,
            pending_spaces: 0,
            text: String::new(),
            wide,
            style,
        });
        for _ in 0..r.pending_spaces {
            r.text.push(' ');
        }
        r.cells += r.pending_spaces;
        r.pending_spaces = 0;
        r.text.push(ch);
        if let Some(zw) = zerowidth {
            r.text.extend(zw.iter());
        }
        r.cells += width;
        if wide {
            self.flush();
        }
    }

    fn finish(mut self) -> LineSnap {
        self.flush();
        LineSnap { runs: self.runs, bgs: self.bgs }
    }
}

fn named_to_theme(theme: &Theme, n: NamedColor) -> Rgb {
    use NamedColor::*;
    match n {
        Foreground | BrightForeground => theme.foreground,
        Background => theme.background,
        Cursor => theme.cursor,
        DimForeground => dim(theme.foreground),
        DimBlack => dim(theme.ansi[0]),
        DimRed => dim(theme.ansi[1]),
        DimGreen => dim(theme.ansi[2]),
        DimYellow => dim(theme.ansi[3]),
        DimBlue => dim(theme.ansi[4]),
        DimMagenta => dim(theme.ansi[5]),
        DimCyan => dim(theme.ansi[6]),
        DimWhite => dim(theme.ansi[7]),
        other => theme.ansi[(other as usize).min(15)],
    }
}

fn resolve(color: Color, theme: &Theme, dynamic: &alacritty_terminal::term::color::Colors) -> Rgb {
    match color {
        Color::Spec(c) => c,
        Color::Named(n) => dynamic[n as usize].unwrap_or_else(|| named_to_theme(theme, n)),
        Color::Indexed(i) => dynamic[i as usize].unwrap_or_else(|| theme.indexed(i)),
    }
}

fn brighten(c: Color) -> Color {
    match c {
        Color::Named(n) if (n as usize) < 8 => Color::Indexed(n as usize as u8 + 8),
        Color::Indexed(i) if i < 8 => Color::Indexed(i + 8),
        other => other,
    }
}

/// Builds a snapshot from a locked terminal.
pub fn build_snapshot<T: EventListener>(
    term: &Term<T>,
    theme: &Theme,
    opts: RenderOptions,
    hl: Highlights<'_>,
) -> Snapshot {
    let cols = term.columns();
    let rows = term.screen_lines();
    let content = term.renderable_content();
    let offset = content.display_offset;
    let dynamic = content.colors;
    let default_bg = resolve(Color::Named(NamedColor::Background), theme, dynamic);
    let default_fg = resolve(Color::Named(NamedColor::Foreground), theme, dynamic);

    // Search highlights as per-row column ranges: row -> (c0, c1, is_current)
    let mut hl_rows: HashMap<usize, Vec<(usize, usize, bool)>> = HashMap::new();
    for (i, m) in hl.matches.iter().enumerate() {
        let (s, e) = (m.start(), m.end());
        let top = -(offset as i32);
        let bottom = rows as i32 - 1 - offset as i32;
        let (l0, l1) = (s.line.0.max(top), e.line.0.min(bottom));
        for line in l0..=l1 {
            let c0 = if line == s.line.0 { s.column.0 } else { 0 };
            let c1 = if line == e.line.0 { e.column.0 } else { cols.saturating_sub(1) };
            hl_rows
                .entry((line + offset as i32) as usize)
                .or_default()
                .push((c0, c1, hl.current == Some(i)));
        }
    }

    let selection = content.selection;
    let mut builders: Vec<LineBuilder> = (0..rows).map(|_| LineBuilder::default()).collect();
    let mut tiles: Vec<ImageTile> = Vec::new();
    let mut has_blink = false;

    for indexed in content.display_iter {
        let point = indexed.point;
        let cell = indexed.cell;
        let Some(vp) = point_to_viewport(offset, point) else { continue };
        if vp.line >= rows || vp.column.0 >= cols {
            continue;
        }
        let (row, col) = (vp.line, vp.column.0);
        let flags = cell.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        if cell.c == PLACEHOLDER {
            if let (Color::Spec(f), Some(Color::Spec(u))) = (cell.fg, cell.underline_color()) {
                let (tile_row, tile_col) = rgb_to_tile(u.r, u.g, u.b);
                tiles.push(ImageTile { row, col, id: rgb_to_id(f.r, f.g, f.b), tile_row, tile_col });
                continue;
            }
        }
        let width = if flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };

        let mut fg_c = cell.fg;
        if opts.bold_is_bright && flags.contains(Flags::BOLD) {
            fg_c = brighten(fg_c);
        }
        let mut fg = resolve(fg_c, theme, dynamic);
        let mut bg = resolve(cell.bg, theme, dynamic);
        if flags.contains(Flags::DIM) && !flags.contains(Flags::BOLD) {
            fg = dim(fg);
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        } else if opts.min_contrast > 1.0 {
            fg = ensure_contrast(fg, bg, opts.min_contrast);
        }

        let selected = selection.map_or(false, |s| s.contains(point));
        if selected {
            bg = theme.selection_bg;
            if let Some(sf) = theme.selection_fg {
                fg = sf;
            }
        } else if let Some(ranges) = hl_rows.get(&row) {
            if let Some(&(_, _, current)) = ranges.iter().find(|(c0, c1, _)| col >= *c0 && col <= *c1) {
                bg = if current { theme.current_match_bg } else { theme.match_bg };
            }
        }

        let hyperlink = cell.hyperlink().is_some();
        let underline = if flags.contains(Flags::UNDERCURL) {
            UnderlineKind::Curly
        } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
            UnderlineKind::Double
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            UnderlineKind::Dotted
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            UnderlineKind::Dashed
        } else if flags.contains(Flags::UNDERLINE) || hyperlink {
            UnderlineKind::Single
        } else {
            UnderlineKind::None
        };
        let raw_ul = cell.underline_color();
        let blink = matches!(raw_ul, Some(Color::Spec(c)) if (c.r, c.g, c.b) == BLINK_MARK);
        let underline_color = if blink { fg } else { raw_ul.map(|c| resolve(c, theme, dynamic)).unwrap_or(fg) };

        let style = Style {
            fg,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            underline,
            underline_color,
            strikeout: flags.contains(Flags::STRIKEOUT),
            link: hyperlink,
            blink,
        };

        has_blink |= blink;
        let b = &mut builders[row];
        if bg != default_bg {
            b.push_bg(col, width, bg);
        }
        let zw = cell.zerowidth();
        if (cell.c == ' ' || cell.c == '\0') && zw.is_none() {
            b.push_blank(col, style);
        } else {
            b.push_char(col, width, cell.c, zw, style);
        }
    }

    let cursor = {
        let c = content.cursor;
        let vp = point_to_viewport(offset, c.point);
        match (c.shape, vp) {
            (AlacCursorShape::Hidden, _) | (_, None) => None,
            (shape, Some(vp)) if vp.line < rows && vp.column.0 < cols => {
                let cell = &term.grid()[c.point];
                Some(CursorSnap {
                    col: vp.column.0,
                    row: vp.line,
                    shape: match shape {
                        AlacCursorShape::Block => CursorShape::Block,
                        AlacCursorShape::Underline => CursorShape::Underline,
                        AlacCursorShape::Beam => CursorShape::Beam,
                        _ => CursorShape::HollowBlock,
                    },
                    ch: cell.c,
                    wide: cell.flags.contains(Flags::WIDE_CHAR),
                    color: dynamic[NamedColor::Cursor as usize].unwrap_or(theme.cursor),
                    text_color: theme.cursor_text,
                })
            }
            _ => None,
        }
    };

    Snapshot {
        cols,
        rows,
        lines: builders.into_iter().map(LineBuilder::finish).collect(),
        tiles,
        cursor,
        foreground: default_fg,
        background: default_bg,
        display_offset: offset,
        history_size: term.history_size(),
        mode: content.mode,
        has_selection: selection.is_some(),
        has_blink,
    }
}

#[allow(dead_code)]
fn _assert_point_is_used(_: Point) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TermSize;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;

    fn term_with(input: &str, cols: usize, rows: usize) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, input.as_bytes());
        term
    }

    fn snap(term: &Term<VoidListener>) -> Snapshot {
        build_snapshot(term, &Theme::default(), RenderOptions::default(), Highlights::default())
    }

    #[test]
    fn plain_text_and_spacing() {
        let t = term_with("hello  world\r\nsecond", 20, 4);
        let s = snap(&t);
        assert_eq!(s.line_text(0), "hello  world");
        assert_eq!(s.line_text(1), "second");
        assert_eq!(s.lines[0].runs.len(), 1, "same-style text is one run");
        assert!(s.lines[2].runs.is_empty());
    }

    #[test]
    fn color_change_splits_runs_and_resolves_palette() {
        let t = term_with("a\x1b[31mb\x1b[0mc", 10, 2);
        let s = snap(&t);
        let runs = &s.lines[0].runs;
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].text, "b");
        assert_eq!(runs[1].fg, Theme::default().ansi[1]);
        assert_eq!(runs[1].col, 1);
    }

    #[test]
    fn truecolor_background_becomes_bg_span() {
        let t = term_with("\x1b[48;2;1;2;3mab\x1b[0m", 10, 2);
        let s = snap(&t);
        assert_eq!(s.lines[0].bgs, vec![BgSpan { col: 0, cells: 2, color: Rgb { r: 1, g: 2, b: 3 } }]);
    }

    #[test]
    fn inverse_swaps_colors() {
        let t = term_with("\x1b[7mx", 5, 1);
        let s = snap(&t);
        let th = Theme::default();
        assert_eq!(s.lines[0].runs[0].fg, th.background);
        assert_eq!(s.lines[0].bgs[0].color, th.foreground);
    }

    #[test]
    fn wide_chars_are_isolated_runs_on_the_grid() {
        let t = term_with("a中b", 10, 1);
        let s = snap(&t);
        let r = &s.lines[0].runs;
        assert_eq!(r.len(), 3);
        assert_eq!((r[1].col, r[1].cells, r[1].text.as_str()), (1, 2, "中"));
        assert_eq!(r[2].col, 3, "char after a wide char sits at col 3");
    }

    #[test]
    fn underlined_blank_cells_keep_their_decoration() {
        let t = term_with("\x1b[4ma  \x1b[0m", 10, 1);
        let s = snap(&t);
        assert_eq!(s.lines[0].runs[0].text, "a  ");
        assert_eq!(s.lines[0].runs[0].underline, UnderlineKind::Single);
    }

    #[test]
    fn cursor_position_and_visibility() {
        let t = term_with("abc", 10, 2);
        let s = snap(&t);
        let c = s.cursor.expect("cursor");
        assert_eq!((c.col, c.row), (3, 0));
        let t = term_with("abc\x1b[?25l", 10, 2);
        assert!(snap(&t).cursor.is_none());
    }

    #[test]
    fn bold_is_bright_option() {
        let t = term_with("\x1b[1;31mx", 5, 1);
        let th = Theme::default();
        let plain = build_snapshot(&t, &th, RenderOptions { bold_is_bright: false, ..Default::default() }, Highlights::default());
        let bright = build_snapshot(&t, &th, RenderOptions { bold_is_bright: true, ..Default::default() }, Highlights::default());
        assert_eq!(plain.lines[0].runs[0].fg, th.ansi[1]);
        assert_eq!(bright.lines[0].runs[0].fg, th.ansi[9]);
        assert!(plain.lines[0].runs[0].bold);
    }

    #[test]
    fn scrollback_exposes_history() {
        let mut input = String::new();
        for i in 0..30 {
            input.push_str(&format!("line{i}\r\n"));
        }
        let mut t = term_with(&input, 20, 5);
        assert!(snap(&t).history_size >= 25);
        t.scroll_display(alacritty_terminal::grid::Scroll::Top);
        let s = snap(&t);
        assert_eq!(s.line_text(0), "line0");
        assert_eq!(s.display_offset, s.history_size);
    }

    #[test]
    fn search_highlight_marks_background() {
        use alacritty_terminal::index::{Column, Line};
        let t = term_with("find me here", 20, 2);
        let m: Match = Point::new(Line(0), Column(5))..=Point::new(Line(0), Column(6));
        let th = Theme::default();
        let s = build_snapshot(&t, &th, RenderOptions::default(), Highlights { matches: &[m], current: Some(0) });
        assert_eq!(s.lines[0].bgs, vec![BgSpan { col: 5, cells: 2, color: th.current_match_bg }]);
    }

    #[test]
    fn sgr_colon_forms_and_underline_color() {
        // 38:2::R:G:B (colon with empty colorspace), 4:3 curly underline, 58;2;R;G;B underline color
        let t = term_with("\x1b[38:2::10:20:30m\x1b[4:3m\x1b[58;2;200;1;2mx\x1b[0m", 5, 1);
        let r = &snap(&t).lines[0].runs[0];
        assert_eq!(r.fg, Rgb { r: 10, g: 20, b: 30 });
        assert_eq!(r.underline, UnderlineKind::Curly);
        assert_eq!(r.underline_color, Rgb { r: 200, g: 1, b: 2 });
    }

    #[test]
    fn all_underline_variants() {
        for (sgr, want) in [
            ("4", UnderlineKind::Single),
            ("4:2", UnderlineKind::Double),
            ("4:3", UnderlineKind::Curly),
            ("4:4", UnderlineKind::Dotted),
            ("4:5", UnderlineKind::Dashed),
        ] {
            let t = term_with(&format!("\x1b[{sgr}mx"), 5, 1);
            assert_eq!(snap(&t).lines[0].runs[0].underline, want, "SGR {sgr}");
        }
    }

    #[test]
    fn dynamic_palette_override_osc4_and_osc11() {
        let t = term_with("\x1b]4;1;rgb:ff/00/00\x07\x1b[31mx\x1b]11;rgb:10/20/30\x07", 5, 1);
        let s = snap(&t);
        assert_eq!(s.lines[0].runs[0].fg, Rgb { r: 255, g: 0, b: 0 }, "OSC 4 overrides palette entry 1");
        assert_eq!(s.background, Rgb { r: 0x10, g: 0x20, b: 0x30 }, "OSC 11 overrides background");
    }

    #[test]
    fn minimum_contrast_lifts_unreadable_text() {
        let t = term_with("\x1b[38;5;17;40mx", 5, 1); // dark blue on black
        let th = Theme::default();
        let off = build_snapshot(&t, &th, RenderOptions::default(), Highlights::default());
        let on = build_snapshot(&t, &th, RenderOptions { min_contrast: 4.5, ..Default::default() }, Highlights::default());
        let bg = on.lines[0].bgs.first().map(|b| b.color).unwrap_or(th.background);
        assert!(crate::theme::contrast_ratio(off.lines[0].runs[0].fg, bg) < 2.0);
        assert!(crate::theme::contrast_ratio(on.lines[0].runs[0].fg, bg) >= 4.4);
    }
}
