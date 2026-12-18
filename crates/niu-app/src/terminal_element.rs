//! Custom gpui element that paints the terminal grid.
//!
//! Every frame: take a [`niu_term::Snapshot`], shape each text run with a forced per-glyph
//! advance (so proportional fallback fonts cannot drift off the cell grid), then paint
//! backgrounds → text → cursor → scrollbar → overlays.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    fill, Corners, FontFeatures, RenderImage, outline, point, px, relative, size, App, BorderStyle, Bounds, Element, ElementId,
    ElementInputHandler, Entity, Font, GlobalElementId, Hsla, InspectorElementId, LayoutId, PaintQuad, Pixels, Point, ShapedLine, Style, TextAlign, TextRun as GpuiTextRun,
    UnderlineStyle, StrikethroughStyle, Window, font,
};
use niu_term::images::{ImageData, Placement};
use niu_term::snapshot::{CursorShape, TextRun, UnderlineKind};

use crate::convert::hsla;
use crate::terminal_view::{Layout, TerminalView};

pub struct TerminalElement {
    view: Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: Entity<TerminalView>) -> Self {
        Self { view }
    }
}

pub struct Prepaint {
    background: Hsla,
    bgs: Vec<(Bounds<Pixels>, Hsla)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    /// (clip rectangle, full image rectangle, bitmap)
    images: Vec<(Bounds<Pixels>, Bounds<Pixels>, Arc<RenderImage>)>,
    decorations: Vec<PaintQuad>,
    cursor_quad: Option<PaintQuad>,
    cursor_glyph: Option<(Point<Pixels>, ShapedLine)>,
    scrollbar: Option<PaintQuad>,
    preedit: Option<(PaintQuad, Point<Pixels>, ShapedLine)>,
    bell: bool,
    line_h: Pixels,
}

fn base_font(family: &str, ligatures: bool) -> Font {
    let mut f = font(family.to_string());
    if !ligatures {
        f.features = FontFeatures(Arc::new(vec![("calt".into(), 0), ("liga".into(), 0), ("clig".into(), 0)]));
    }
    f
}

/// RGBA (straight alpha) -> gpui's BGRA `RenderImage`.
fn render_image(data: &ImageData) -> Option<Arc<RenderImage>> {
    let mut bgra = data.rgba.clone();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let img = image::RgbaImage::from_raw(data.width, data.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

/// Underline kinds gpui's text layer cannot draw; we paint them as quads.
fn custom_underline(k: UnderlineKind) -> bool {
    matches!(k, UnderlineKind::Double | UnderlineKind::Dotted | UnderlineKind::Dashed)
}

fn underline_quads(run: &TextRun, origin: Point<Pixels>, cell_w: f32, line_h: f32, out: &mut Vec<PaintQuad>) {
    let color = hsla(run.underline_color);
    let width = run.cells as f32 * cell_w;
    let bottom = f32::from(origin.y) + line_h;
    let x0 = f32::from(origin.x);
    let mut rect = |x: f32, y: f32, w: f32| {
        out.push(fill(Bounds::new(point(px(x), px(y)), size(px(w), px(1.0))), color));
    };
    match run.underline {
        UnderlineKind::Double => {
            rect(x0, bottom - 3.0, width);
            rect(x0, bottom - 1.0, width);
        }
        UnderlineKind::Dotted => {
            let (dot, period): (f32, f32) = (1.5, 3.0);
            let mut x = 0.0;
            while x < width {
                rect(x0 + x, bottom - 2.0, dot.min(width - x));
                x += period;
            }
        }
        UnderlineKind::Dashed => {
            let (dash, period): (f32, f32) = (4.0, 6.0);
            let mut x = 0.0;
            while x < width {
                rect(x0 + x, bottom - 2.0, dash.min(width - x));
                x += period;
            }
        }
        _ => {}
    }
}

fn shape_run(
    ts: &gpui::WindowTextSystem,
    base: &Font,
    font_size: Pixels,
    cell_w: Pixels,
    run: &TextRun,
) -> ShapedLine {
    let mut f = base.clone();
    if run.bold {
        f = f.bold();
    }
    if run.italic {
        f = f.italic();
    }
    let underline = matches!(run.underline, UnderlineKind::Single | UnderlineKind::Curly).then(|| UnderlineStyle {
        thickness: px(1.0),
        color: Some(hsla(run.underline_color)),
        // Double/dotted/dashed are painted separately as quads (see `underline_quads`).
        wavy: run.underline == UnderlineKind::Curly,
    });
    let strikethrough = run.strikeout.then(|| StrikethroughStyle { thickness: px(1.0), color: Some(hsla(run.fg)) });
    let tr = GpuiTextRun {
        len: run.text.len(),
        font: f,
        color: hsla(run.fg),
        background_color: None,
        underline,
        strikethrough,
    };
    let force = if run.wide { cell_w * 2.0 } else { cell_w };
    ts.shape_line(run.text.clone().into(), font_size, &[tr], Some(force))
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let view = self.view.read(cx);
        let session = view.session.clone();
        let theme = view.theme.clone();
        let family = view.font_family.to_string();
        let ligatures = view.config.font.ligatures;
        let pad = px(view.config.window.padding);
        let line_mult = view.config.font.line_height;
        let font_size = px(view.font_size);
        let focused = view.focus_handle_is_focused(window);
        let cursor_on = view.cursor_visible || !view.config.terminal.cursor_blink;
        let bell = view.bell;
        let marked = view.ime_marked.clone();
        let text_blink_on = view.text_blink_on;

        let ts = window.text_system().clone();
        let base = base_font(&family, ligatures);
        let font_id = ts.resolve_font(&base);
        let cell_w = ts
            .advance(font_id, font_size, 'm')
            .map(|s| s.width)
            .unwrap_or(font_size * 0.6);
        let cell_w = px(f32::from(cell_w).max(1.0));
        let line_h = px((f32::from(font_size) * line_mult).round().max(1.0));

        let origin = bounds.origin + point(pad, pad);
        let avail_w = f32::from(bounds.size.width - pad * 2.0).max(0.0);
        let avail_h = f32::from(bounds.size.height - pad * 2.0).max(0.0);
        let cols = ((avail_w / f32::from(cell_w)).floor() as u16).max(2);
        let rows = ((avail_h / f32::from(line_h)).floor() as u16).max(1);
        session.resize(cols, rows, f32::from(cell_w).ceil() as u16, f32::from(line_h).ceil() as u16);

        let snap = session.snapshot(&theme);
        let cw = f32::from(cell_w);
        let lh = f32::from(line_h);
        let cell_origin = |col: usize, row: usize| point(origin.x + px(col as f32 * cw), origin.y + px(row as f32 * lh));

        let mut bgs = Vec::new();
        let mut lines = Vec::new();
        let mut decorations = Vec::new();
        for (row, line) in snap.lines.iter().enumerate() {
            for span in &line.bgs {
                let o = cell_origin(span.col, row);
                bgs.push((Bounds::new(o, size(px(span.cells as f32 * cw), line_h)), hsla(span.color)));
            }
            for run in &line.runs {
                if run.blink && !text_blink_on {
                    continue; // hidden half of the blink cycle
                }
                let shaped = shape_run(&ts, &base, font_size, cell_w, run);
                let o = cell_origin(run.col, row);
                if custom_underline(run.underline) {
                    underline_quads(run, o, cw, lh, &mut decorations);
                }
                lines.push((o, shaped));
            }
        }

        // Inline images: one clipped draw per horizontal run of tiles.
        let mut images = Vec::new();
        if !snap.tiles.is_empty() || !self.view.read(cx).image_cache.is_empty() {
            let cache = self.view.read(cx).image_cache.clone();
            let mut fresh: Vec<(u32, Arc<RenderImage>)> = Vec::new();
            let mut placements: HashMap<u32, Arc<Placement>> = HashMap::new();
            let mut tiles = snap.tiles.clone();
            tiles.sort_by_key(|t| (t.id, t.row, t.col));
            let mut i = 0;
            while i < tiles.len() {
                let t0 = tiles[i];
                let mut j = i + 1;
                while j < tiles.len()
                    && tiles[j].id == t0.id
                    && tiles[j].row == t0.row
                    && tiles[j].tile_row == t0.tile_row
                    && tiles[j].col == tiles[j - 1].col + 1
                    && tiles[j].tile_col == tiles[j - 1].tile_col + 1
                {
                    j += 1;
                }
                let placement = placements.entry(t0.id).or_insert_with(|| session.image(t0.id).unwrap_or_else(|| Arc::new(Placement {
                    data: Arc::new(ImageData { width: 0, height: 0, rgba: Vec::new() }),
                    cols: 0,
                    rows: 0,
                })));
                if placement.cols > 0 {
                    let img = cache.get(&t0.id).cloned().or_else(|| {
                        let built = render_image(&placement.data)?;
                        fresh.push((t0.id, built.clone()));
                        Some(built)
                    });
                    if let Some(img) = img {
                        let oc = t0.col as f32 - t0.tile_col as f32;
                        let or = t0.row as f32 - t0.tile_row as f32;
                        let full = Bounds::new(
                            point(origin.x + px(oc * cw), origin.y + px(or * lh)),
                            size(px(placement.cols as f32 * cw), px(placement.rows as f32 * lh)),
                        );
                        let clip = Bounds::new(cell_origin(t0.col, t0.row), size(px((j - i) as f32 * cw), line_h));
                        images.push((clip, full, img));
                    }
                }
                i = j;
            }
            let stale: Vec<u32> = cache.keys().copied().filter(|id| session.image(*id).is_none()).collect();
            for id in &stale {
                if let Some(img) = cache.get(id) {
                    let _ = window.drop_image(img.clone());
                }
            }
            if !fresh.is_empty() || !stale.is_empty() {
                self.view.update(cx, |v, _| {
                    v.image_cache.extend(fresh);
                    for id in stale {
                        v.image_cache.remove(&id);
                    }
                });
            }
        }

        // Cursor.
        let mut cursor_quad = None;
        let mut cursor_glyph = None;
        let mut cursor_bounds = Bounds::new(origin, size(cell_w, line_h));
        if let Some(c) = snap.cursor {
            let o = cell_origin(c.col, c.row);
            let w = if c.wide { cell_w * 2.0 } else { cell_w };
            let cell = Bounds::new(o, size(w, line_h));
            cursor_bounds = cell;
            let color = hsla(c.color);
            if !focused {
                cursor_quad = Some(outline(cell, color, BorderStyle::Solid));
            } else if cursor_on {
                match c.shape {
                    CursorShape::Block => {
                        cursor_quad = Some(fill(cell, color));
                        if c.ch != ' ' && c.ch != '\0' {
                            let run = TextRun {
                                col: c.col,
                                cells: if c.wide { 2 } else { 1 },
                                text: c.ch.to_string(),
                                wide: c.wide,
                                fg: c.text_color,
                                bold: false,
                                italic: false,
                                underline: UnderlineKind::None,
                                underline_color: c.text_color,
                                strikeout: false,
                                link: false,
                                blink: false,
                            };
                            cursor_glyph = Some((o, shape_run(&ts, &base, font_size, cell_w, &run)));
                        }
                    }
                    CursorShape::Underline => {
                        cursor_quad = Some(fill(Bounds::new(point(o.x, o.y + line_h - px(2.0)), size(w, px(2.0))), color));
                    }
                    CursorShape::Beam => {
                        cursor_quad = Some(fill(Bounds::new(o, size(px(2.0), line_h)), color));
                    }
                    CursorShape::HollowBlock => cursor_quad = Some(outline(cell, color, BorderStyle::Solid)),
                }
            }
        }

        // IME pre-edit text, drawn over the cursor cell.
        let preedit = marked.filter(|m| !m.is_empty()).map(|m| {
            let n = m.chars().count() as f32;
            let o = cursor_bounds.origin;
            let bg = fill(Bounds::new(o, size(px(n * cw), line_h)), hsla(theme.background));
            let run = TextRun {
                col: 0,
                cells: m.chars().count(),
                text: m,
                wide: false,
                fg: theme.foreground,
                bold: false,
                italic: false,
                underline: UnderlineKind::Single,
                underline_color: theme.foreground,
                strikeout: false,
                link: false,
                blink: false,
            };
            (bg, o, shape_run(&ts, &base, font_size, cell_w, &run))
        });

        // Scrollbar (only while scrolled back).
        let scrollbar = (snap.display_offset > 0 && snap.history_size > 0).then(|| {
            let track_h = lh * snap.rows as f32;
            let total = (snap.rows + snap.history_size) as f32;
            let thumb_h = (track_h * snap.rows as f32 / total).max(24.0);
            let frac = 1.0 - snap.display_offset as f32 / snap.history_size as f32;
            let y = origin.y + px((track_h - thumb_h) * frac);
            let mut c = hsla(theme.foreground);
            c.a = 0.35;
            fill(Bounds::new(point(bounds.right() - px(6.0), y), size(px(4.0), px(thumb_h))), c)
        });

        let background = hsla(snap.background);
        let layout = Layout {
            origin,
            cell_w: cw,
            line_h: lh,
            cols: snap.cols,
            rows: snap.rows,
            cursor_bounds,
            bounds,
        };
        let has_blink = snap.has_blink;
        self.view.update(cx, |v, _| {
            v.layout = Some(layout);
            v.has_blink = has_blink;
        });

        Prepaint { background, bgs, lines, images, decorations, cursor_quad, cursor_glyph, scrollbar, preedit, bell, line_h }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle_clone();
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.view.clone()), cx);

        window.paint_quad(fill(bounds, prepaint.background));
        for (b, c) in prepaint.bgs.drain(..) {
            window.paint_quad(fill(b, c));
        }
        for (clip, full, img) in prepaint.images.drain(..) {
            if let Err(e) = window.paint_image(clip, full, Corners::default(), img, 0, false) {
                log::debug!("image paint failed: {e:#}");
            }
        }
        let line_h = prepaint.line_h;
        for (origin, line) in prepaint.lines.drain(..) {
            if let Err(e) = line.paint(origin, line_h, TextAlign::Left, None, window, cx) {
                log::debug!("text paint failed: {e:#}");
            }
        }
        for q in prepaint.decorations.drain(..) {
            window.paint_quad(q);
        }
        if let Some(q) = prepaint.cursor_quad.take() {
            window.paint_quad(q);
        }
        if let Some((o, line)) = prepaint.cursor_glyph.take() {
            let _ = line.paint(o, line_h, TextAlign::Left, None, window, cx);
        }
        if let Some((bg, o, line)) = prepaint.preedit.take() {
            window.paint_quad(bg);
            let _ = line.paint(o, line_h, TextAlign::Left, None, window, cx);
        }
        if let Some(q) = prepaint.scrollbar.take() {
            window.paint_quad(q);
        }
        if prepaint.bell {
            window.paint_quad(fill(bounds, gpui::rgba(0xffffff30)));
        }
    }
}
