//! PTY output filter: recognises inline-image sequences and shell-integration OSCs.
//!
//! Everything else is forwarded byte-for-byte. Recognised sequences:
//!
//! | sequence | action |
//! |---|---|
//! | `DCS … q … ST` (sixel) | decoded, replaced by placeholder cells ([`crate::images`]) |
//! | `OSC 1337 ; File=… : base64 ST` (iTerm2) | decoded, replaced by placeholder cells |
//! | `APC G … ST` (kitty graphics) | transmit / put / delete / query, replies written to the PTY |
//! | `OSC 7`, `OSC 9;9`, `OSC 133` | reported as [`StreamEvent`]s, and still forwarded |
//!
//! The filter is a byte-wise state machine, so sequences may be split across reads at any point.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine;

use crate::images::{emit_placeholders, fit_cells, ImageData, ImageStore, MAX_DIM, MAX_PIXELS};
use crate::io_loop::StreamFilter;

/// Largest image payload accepted before the sequence is discarded.
pub const DEFAULT_MAX_CAPTURE: usize = 64 * 1024 * 1024;
const SMALL_CAP: usize = 8 * 1024;
const CSI_CAP: usize = 64;

/// vte drops SGR 5/6 (blink). The filter turns it into an otherwise-invisible marker: the cell's
/// *underline colour* is set to this value, which the snapshot reads back as `blink`.
pub const BLINK_MARK: (u8, u8, u8) = (0x4E, 0x49, 0x55);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellInfo {
    pub cell_w: u32,
    pub cell_h: u32,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Working directory reported via OSC 7 or OSC 9;9.
    Cwd(String),
    /// OSC 133;D — a command finished (exit code if reported).
    CommandFinished(Option<i32>),
    /// OSC 133;A — the shell is drawing a new prompt.
    PromptStart,
}

#[derive(Clone)]
pub struct StreamContext {
    pub store: Arc<ImageStore>,
    pub cell_info: Arc<dyn Fn() -> CellInfo + Send + Sync>,
    pub on_event: Arc<dyn Fn(StreamEvent) + Send + Sync>,
    /// Writes bytes back to the program (kitty graphics replies).
    pub reply: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    pub images: bool,
    pub max_capture: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Ground,
    Esc,
    Csi,
    Str,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dcs,
    Osc,
    Apc,
}

#[derive(Clone, PartialEq, Debug)]
enum Cap {
    Small,
    Sixel,
    Iterm,
    Kitty,
}

#[derive(Clone, PartialEq, Debug)]
enum Phase {
    Undecided,
    Capture(Cap),
    Skip,
    Discard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Term {
    Bel,
    St,
}

struct KittyTransfer {
    ctrl: HashMap<String, String>,
    payload: Vec<u8>,
}

pub struct Filter {
    ctx: StreamContext,
    st: St,
    kind: Kind,
    phase: Phase,
    pending_esc: bool,
    buf: Vec<u8>,
    csi: Vec<u8>,
    kitty: Option<KittyTransfer>,
    marks: Vec<usize>,
}

impl Filter {
    pub fn new(ctx: StreamContext) -> Self {
        Self { ctx, st: St::Ground, kind: Kind::Osc, phase: Phase::Undecided, pending_esc: false, buf: Vec::new(), csi: Vec::new(), kitty: None, marks: Vec::new() }
    }

    fn introducer(&self) -> &'static [u8] {
        match self.kind {
            Kind::Dcs => b"\x1bP",
            Kind::Osc => b"\x1b]",
            Kind::Apc => b"\x1b_",
        }
    }

    fn begin(&mut self, kind: Kind) {
        self.kind = kind;
        self.st = St::Str;
        self.phase = Phase::Undecided;
        self.pending_esc = false;
        self.buf.clear();
    }

    fn to_skip(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.introducer());
        out.extend_from_slice(&self.buf);
        self.buf.clear();
        self.phase = Phase::Skip;
    }

    /// Tries to classify an undecided string after `buf` grew.
    fn decide(&mut self, out: &mut Vec<u8>) {
        match self.kind {
            Kind::Apc => match self.buf.first() {
                Some(b'G') if self.ctx.images => {
                    self.phase = Phase::Capture(Cap::Kitty);
                }
                Some(_) => self.to_skip(out),
                None => {}
            },
            Kind::Osc => match osc_class(&self.buf, self.ctx.images) {
                Some(Some(cap)) => self.phase = Phase::Capture(cap),
                Some(None) => self.to_skip(out),
                None => {}
            },
            Kind::Dcs => {
                let Some(&last) = self.buf.last() else { return };
                match last {
                    b'0'..=b'9' | b';' | b':' => {
                        if self.buf.len() > 32 {
                            self.to_skip(out);
                        }
                    }
                    b'q' if self.ctx.images => {
                        // keep the numeric parameters out of the sixel body
                        self.buf.pop();
                        self.phase = Phase::Capture(Cap::Sixel);
                        // parameters are not needed: unset pixels are always transparent
                        self.buf.clear();
                    }
                    _ => self.to_skip(out),
                }
            }
        }
    }

    fn str_byte(&mut self, b: u8, out: &mut Vec<u8>) -> bool {
        if self.pending_esc {
            self.pending_esc = false;
            if b == b'\\' {
                self.finish(Term::St, out);
                self.st = St::Ground;
                return false;
            }
            // ESC not followed by `\`: the string is aborted and a new sequence begins.
            self.abort();
            self.st = St::Esc;
            return true;
        }
        if b == 0x1b {
            self.pending_esc = true;
            return false;
        }
        if self.kind == Kind::Osc && b == 0x07 {
            self.finish(Term::Bel, out);
            self.st = St::Ground;
            return false;
        }
        if b == 0x18 || b == 0x1a {
            if self.phase == Phase::Skip {
                out.push(b);
            }
            self.abort();
            self.st = St::Ground;
            return false;
        }
        match &self.phase {
            Phase::Undecided => {
                self.buf.push(b);
                self.decide(out);
                // A freshly-decided passthrough already flushed; a capture keeps the byte.
            }
            Phase::Capture(cap) => {
                let limit = if *cap == Cap::Small { SMALL_CAP } else { self.ctx.max_capture };
                if self.buf.len() >= limit {
                    if *cap == Cap::Small {
                        self.buf.push(b);
                        self.to_skip(out);
                    } else {
                        self.buf.clear();
                        self.buf.shrink_to_fit();
                        self.phase = Phase::Discard;
                    }
                } else {
                    self.buf.push(b);
                }
            }
            Phase::Skip => out.push(b),
            Phase::Discard => {}
        }
        false
    }

    fn abort(&mut self) {
        self.buf.clear();
        self.phase = Phase::Undecided;
    }

    fn finish(&mut self, term: Term, out: &mut Vec<u8>) {
        let term_bytes: &[u8] = if term == Term::Bel { b"\x07" } else { b"\x1b\\" };
        let phase = std::mem::replace(&mut self.phase, Phase::Undecided);
        let buf = std::mem::take(&mut self.buf);
        match phase {
            Phase::Undecided => {
                out.extend_from_slice(self.introducer());
                out.extend_from_slice(&buf);
                out.extend_from_slice(term_bytes);
            }
            Phase::Skip => out.extend_from_slice(term_bytes),
            Phase::Discard => {}
            Phase::Capture(Cap::Small) => {
                self.handle_small(&buf);
                out.extend_from_slice(self.introducer());
                out.extend_from_slice(&buf);
                out.extend_from_slice(term_bytes);
                if buf == b"133;A" || buf.starts_with(b"133;A;") {
                    self.marks.push(out.len());
                }
            }
            Phase::Capture(Cap::Sixel) => match crate::sixel::decode(&buf) {
                Ok(img) => self.place(img, None, None, false, out),
                Err(e) => log::debug!("sixel: {e}"),
            },
            Phase::Capture(Cap::Iterm) => self.handle_iterm(&buf, out),
            Phase::Capture(Cap::Kitty) => self.handle_kitty(&buf, out),
        }
    }

    /// Stores an image and writes its placeholder cells.
    fn place(&mut self, img: ImageData, want_cols: Option<u32>, want_rows: Option<u32>, keep_cursor: bool, out: &mut Vec<u8>) {
        let info = (self.ctx.cell_info)();
        let (cols, rows) = fit_cells(img.width, img.height, info.cell_w, info.cell_h, info.cols, want_cols, want_rows);
        self.place_arc(Arc::new(img), cols, rows, keep_cursor, out);
    }

    fn place_arc(&mut self, img: Arc<ImageData>, cols: u32, rows: u32, keep_cursor: bool, out: &mut Vec<u8>) -> u32 {
        let id = self.ctx.store.add_placement(img, cols, rows);
        emit_placeholders(out, id, cols, rows, keep_cursor);
        id
    }

    // ----- OSC 7 / 9;9 / 133 ---------------------------------------------------------------

    fn handle_small(&self, buf: &[u8]) {
        let Ok(text) = std::str::from_utf8(buf) else { return };
        if let Some(rest) = text.strip_prefix("7;") {
            if let Some(p) = parse_osc7(rest) {
                (self.ctx.on_event)(StreamEvent::Cwd(p));
            }
        } else if let Some(rest) = text.strip_prefix("9;9;") {
            let p = rest.trim().trim_matches('"');
            if !p.is_empty() {
                (self.ctx.on_event)(StreamEvent::Cwd(p.to_string()));
            }
        } else if let Some(rest) = text.strip_prefix("133;") {
            let mut parts = rest.split(';');
            match parts.next() {
                Some("A") => (self.ctx.on_event)(StreamEvent::PromptStart),
                Some("D") => {
                    let code = parts.next().and_then(|c| c.parse::<i32>().ok());
                    (self.ctx.on_event)(StreamEvent::CommandFinished(code));
                }
                _ => {}
            }
        }
    }

    // ----- iTerm2 inline images ------------------------------------------------------------

    fn handle_iterm(&mut self, buf: &[u8], out: &mut Vec<u8>) {
        let Some(rest) = buf.strip_prefix(b"1337;File=") else { return };
        let Some(colon) = rest.iter().position(|&b| b == b':') else { return };
        let (args, b64) = (&rest[..colon], &rest[colon + 1..]);
        let mut kv: HashMap<&str, &str> = HashMap::new();
        for part in std::str::from_utf8(args).unwrap_or("").split(';') {
            if let Some((k, v)) = part.split_once('=') {
                kv.insert(k, v);
            }
        }
        if kv.get("inline").copied() != Some("1") {
            return; // file download, not an inline image
        }
        let Some(bytes) = b64_decode(b64) else { return };
        let img = match decode_image(&bytes) {
            Ok(i) => i,
            Err(e) => {
                log::debug!("iterm2 image: {e}");
                return;
            }
        };
        let info = (self.ctx.cell_info)();
        let w = parse_dim(kv.get("width").copied(), info.cell_w, info.cols);
        let h = parse_dim(kv.get("height").copied(), info.cell_h, info.rows);
        self.place(img, w, h, false, out);
    }

    // ----- kitty graphics ------------------------------------------------------------------

    fn handle_kitty(&mut self, buf: &[u8], out: &mut Vec<u8>) {
        let body = &buf[1..]; // drop the leading 'G'
        let (ctrl_raw, payload) = match body.iter().position(|&b| b == b';') {
            Some(p) => (&body[..p], &body[p + 1..]),
            None => (body, &body[body.len()..]),
        };
        let ctrl = parse_kitty_ctrl(std::str::from_utf8(ctrl_raw).unwrap_or(""));
        let more = ctrl.get("m").map(String::as_str) == Some("1");

        if let Some(t) = self.kitty.as_mut() {
            t.payload.extend_from_slice(payload);
            if t.payload.len() > self.ctx.max_capture {
                self.kitty = None;
                return;
            }
            if more {
                return;
            }
            let t = self.kitty.take().expect("active transfer");
            self.run_kitty(&t.ctrl, &t.payload, out);
            return;
        }
        if more {
            self.kitty = Some(KittyTransfer { ctrl, payload: payload.to_vec() });
            return;
        }
        self.run_kitty(&ctrl, payload, out);
    }

    fn kitty_reply(&self, ctrl: &HashMap<String, String>, result: Result<(), String>) {
        let id = ctrl.get("i").or_else(|| ctrl.get("I"));
        let Some(id) = id else { return };
        let quiet: u8 = ctrl.get("q").and_then(|v| v.parse().ok()).unwrap_or(0);
        let key = if ctrl.contains_key("i") { "i" } else { "I" };
        let msg = match result {
            Ok(()) if quiet == 0 => "OK".to_string(),
            Err(e) if quiet < 2 => e,
            _ => return,
        };
        (self.ctx.reply)(format!("\x1b_G{key}={id};{msg}\x1b\\").into_bytes());
    }

    fn run_kitty(&mut self, ctrl: &HashMap<String, String>, payload: &[u8], out: &mut Vec<u8>) {
        let num = |k: &str| ctrl.get(k).and_then(|v| v.parse::<u32>().ok());
        let action = ctrl.get("a").map(String::as_str).unwrap_or("t");
        let client_id = num("i").or_else(|| num("I")).unwrap_or(0);
        match action {
            "q" => {
                let r = self.kitty_decode(ctrl, payload).map(|_| ());
                self.kitty_reply(ctrl, r);
            }
            "t" | "T" => match self.kitty_decode(ctrl, payload) {
                Ok(img) => {
                    let img = Arc::new(img);
                    self.ctx.store.put_kitty(client_id, img.clone());
                    self.kitty_reply(ctrl, Ok(()));
                    if action == "T" {
                        self.kitty_display(ctrl, img, out);
                    }
                }
                Err(e) => self.kitty_reply(ctrl, Err(e)),
            },
            "p" => match self.ctx.store.get_kitty(client_id) {
                Some(img) => {
                    self.kitty_display(ctrl, img, out);
                    self.kitty_reply(ctrl, Ok(()));
                }
                None => self.kitty_reply(ctrl, Err("ENOENT:no such image".into())),
            },
            "d" => {
                let what = ctrl.get("d").map(String::as_str).unwrap_or("a");
                let pid = num("p");
                match what {
                    // lowercase: remove placements, keep the bitmap for a later `a=p`
                    "a" => self.ctx.store.delete_all_kitty_placements(),
                    "A" => self.ctx.store.clear(),
                    "i" | "n" => self.ctx.store.delete_kitty_placements(client_id, pid),
                    "I" | "N" => {
                        if pid.is_some() {
                            self.ctx.store.delete_kitty_placements(client_id, pid);
                        } else {
                            self.ctx.store.delete_kitty(client_id);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn kitty_display(&mut self, ctrl: &HashMap<String, String>, img: Arc<ImageData>, out: &mut Vec<u8>) {
        let num = |k: &str| ctrl.get(k).and_then(|v| v.parse::<u32>().ok()).filter(|v| *v > 0);
        let img = if ["x", "y", "w", "h"].iter().any(|k| ctrl.contains_key(*k)) {
            let g = |k: &str| ctrl.get(k).and_then(|v| v.parse::<u32>().ok());
            let (x, y) = (g("x").unwrap_or(0), g("y").unwrap_or(0));
            let (w, h) = (g("w").filter(|v| *v > 0).unwrap_or(img.width), g("h").filter(|v| *v > 0).unwrap_or(img.height));
            match crate::images::crop(&img, x, y, w, h) {
                Some(c) => Arc::new(c),
                None => return, // empty crop: nothing to draw
            }
        } else {
            img
        };
        let info = (self.ctx.cell_info)();
        let (cols, rows) = fit_cells(img.width, img.height, info.cell_w, info.cell_h, info.cols, num("c"), num("r"));
        let keep = ctrl.get("C").map(String::as_str) == Some("1");
        let client = ctrl.get("i").or_else(|| ctrl.get("I")).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let pid = ctrl.get("p").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        if pid != 0 {
            // re-using a placement id replaces the earlier placement
            self.ctx.store.delete_kitty_placements(client, Some(pid));
        }
        let id = self.place_arc(img, cols, rows, keep, out);
        self.ctx.store.record_kitty_placement(client, pid, id);
    }

    fn kitty_decode(&self, ctrl: &HashMap<String, String>, payload: &[u8]) -> Result<ImageData, String> {
        let medium = ctrl.get("t").map(String::as_str).unwrap_or("d");
        if medium != "d" {
            return Err("EINVAL:only direct transmission (t=d) is supported".into());
        }
        let raw = b64_decode(payload).ok_or_else(|| "EINVAL:bad base64".to_string())?;
        let data = if ctrl.get("o").map(String::as_str) == Some("z") {
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, self.ctx.max_capture)
                .map_err(|_| "EINVAL:bad zlib data".to_string())?
        } else {
            raw
        };
        let num = |k: &str| ctrl.get(k).and_then(|v| v.parse::<u32>().ok());
        match ctrl.get("f").map(String::as_str).unwrap_or("32") {
            "100" => decode_image(&data).map_err(|e| format!("EINVAL:{e}")),
            f @ ("24" | "32") => {
                let (w, h) = (num("s").ok_or("EINVAL:missing s")?, num("v").ok_or("EINVAL:missing v")?);
                let bpp = if f == "24" { 3 } else { 4 };
                if (w as u64) * (h as u64) > MAX_PIXELS || w > MAX_DIM || h > MAX_DIM {
                    return Err("EINVAL:image too large".into());
                }
                if data.len() != (w as usize) * (h as usize) * bpp {
                    return Err("EINVAL:payload size does not match s×v".into());
                }
                let rgba = if bpp == 4 {
                    data
                } else {
                    let mut v = Vec::with_capacity(data.len() / 3 * 4);
                    for px in data.chunks_exact(3) {
                        v.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                    v
                };
                ImageData::new(w, h, rgba).ok_or_else(|| "EINVAL:invalid dimensions".to_string())
            }
            other => Err(format!("EINVAL:unsupported format f={other}")),
        }
    }
}

impl StreamFilter for Filter {
    fn take_marks(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.marks)
    }

    fn filter(&mut self, input: &[u8], out: &mut Vec<u8>) {
        let mut i = 0;
        while i < input.len() {
            match self.st {
                St::Ground => match input[i..].iter().position(|&b| b == 0x1b) {
                    Some(p) => {
                        out.extend_from_slice(&input[i..i + p]);
                        i += p + 1;
                        self.st = St::Esc;
                    }
                    None => {
                        out.extend_from_slice(&input[i..]);
                        break;
                    }
                },
                St::Esc => {
                    let b = input[i];
                    i += 1;
                    match b {
                        b'[' => {
                            self.csi.clear();
                            self.st = St::Csi;
                        }
                        b'P' => self.begin(Kind::Dcs),
                        b']' => self.begin(Kind::Osc),
                        b'_' => self.begin(Kind::Apc),
                        0x1b => out.push(0x1b),
                        _ => {
                            out.push(0x1b);
                            out.push(b);
                            self.st = St::Ground;
                        }
                    }
                }
                St::Csi => {
                    let b = input[i];
                    i += 1;
                    match b {
                        0x20..=0x3f => {
                            self.csi.push(b);
                            if self.csi.len() > CSI_CAP {
                                out.extend_from_slice(b"\x1b[");
                                out.extend_from_slice(&self.csi);
                                self.csi.clear();
                                self.st = St::Ground;
                            }
                        }
                        0x40..=0x7e => {
                            match (b, rewrite_sgr(&self.csi)) {
                                (b'm', Some(new)) => out.extend_from_slice(&new),
                                _ => {
                                    out.extend_from_slice(b"\x1b[");
                                    out.extend_from_slice(&self.csi);
                                    out.push(b);
                                }
                            }
                            self.csi.clear();
                            self.st = St::Ground;
                        }
                        _ => {
                            // control byte inside CSI: flush what we held and reprocess it
                            out.extend_from_slice(b"\x1b[");
                            out.extend_from_slice(&self.csi);
                            self.csi.clear();
                            self.st = St::Ground;
                            i -= 1;
                        }
                    }
                }
                St::Str => {
                    let b = input[i];
                    i += 1;
                    if self.str_byte(b, out) {
                        i -= 1; // re-read `b` in the Esc state
                    }
                }
            }
        }
    }
}

// ----- helpers -------------------------------------------------------------------------------

/// Rewrites an SGR parameter string that turns blink on (5/6) or off (25).
///
/// Returns `None` when there is nothing to change (the sequence is forwarded as it was).
fn rewrite_sgr(params: &[u8]) -> Option<Vec<u8>> {
    if params.is_empty() || !params.iter().all(|b| b.is_ascii_digit() || *b == b';' || *b == b':') {
        return None;
    }
    let text = std::str::from_utf8(params).ok()?;
    let toks: Vec<&str> = text.split(';').collect();
    let mut kept: Vec<&str> = Vec::with_capacity(toks.len());
    let (mut blink_on, mut blink_off) = (false, false);
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        if t.contains(':') {
            kept.push(t); // colon sub-parameters are self-contained (4:3, 38:2::r:g:b)
            i += 1;
            continue;
        }
        match t {
            "38" | "48" | "58" => {
                let take = match toks.get(i + 1).copied() {
                    Some("2") => 5,
                    Some("5") => 3,
                    _ => 1,
                };
                for k in 0..take.min(toks.len() - i) {
                    kept.push(toks[i + k]);
                }
                i += take;
            }
            "5" | "6" => {
                blink_on = true;
                i += 1;
            }
            "25" => {
                blink_off = true;
                i += 1;
            }
            _ => {
                kept.push(t);
                i += 1;
            }
        }
    }
    if !blink_on && !blink_off {
        return None;
    }
    let mut parts: Vec<String> = kept.iter().map(|k| k.to_string()).collect();
    if blink_on {
        parts.push(format!("58;2;{};{};{}", BLINK_MARK.0, BLINK_MARK.1, BLINK_MARK.2));
    } else {
        parts.push("59".into());
    }
    Some(format!("\x1b[{}m", parts.join(";")).into_bytes())
}

/// `None`: undecided; `Some(None)`: pass through; `Some(Some(cap))`: capture.
fn osc_class(buf: &[u8], images: bool) -> Option<Option<Cap>> {
    if buf.is_empty() {
        return None;
    }
    let digits = buf.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == buf.len() {
        return if digits > 5 { Some(None) } else { None };
    }
    if buf[digits] != b';' || digits == 0 || digits > 5 {
        return Some(None);
    }
    let ps: u32 = std::str::from_utf8(&buf[..digits]).ok()?.parse().ok()?;
    match ps {
        7 | 9 | 133 => Some(Some(Cap::Small)),
        1337 if images => {
            const PREFIX: &[u8] = b"1337;File=";
            if buf.len() >= PREFIX.len() {
                Some(buf.starts_with(PREFIX).then_some(Cap::Iterm))
            } else if PREFIX.starts_with(buf) {
                None
            } else {
                Some(None)
            }
        }
        _ => Some(None),
    }
}

/// `file://host/path` → local path (percent-decoded; Windows drive paths unwrapped).
pub fn parse_osc7(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let raw = path.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).ok()?, 16) {
                bytes.push(v);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let mut p = String::from_utf8(bytes).ok()?;
    // "/C:/Users/me" -> "C:/Users/me"
    let b = p.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        p.remove(0);
    }
    (!p.is_empty()).then_some(p)
}

fn b64_decode(data: &[u8]) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = data.iter().copied().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(cleaned).ok()
}

/// Decodes PNG/JPEG/GIF (first frame) into RGBA, validating size before allocating.
pub fn decode_image(bytes: &[u8]) -> Result<ImageData, String> {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let (w, h) = reader.into_dimensions().map_err(|e| e.to_string())?;
    if w > MAX_DIM || h > MAX_DIM || (w as u64) * (h as u64) > MAX_PIXELS {
        return Err("image too large".into());
    }
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?.into_rgba8();
    ImageData::new(img.width(), img.height(), img.into_raw()).ok_or_else(|| "invalid image".to_string())
}

/// iTerm2 size spec: `N` cells, `Npx`, `N%`, or `auto`.
fn parse_dim(spec: Option<&str>, cell_px: u32, total_cells: u32) -> Option<u32> {
    let s = spec?.trim();
    if s.is_empty() || s == "auto" {
        return None;
    }
    if let Some(px) = s.strip_suffix("px") {
        let v: u32 = px.parse().ok()?;
        return Some(v.div_ceil(cell_px.max(1)).max(1));
    }
    if let Some(pc) = s.strip_suffix('%') {
        let v: f64 = pc.parse().ok()?;
        return Some(((total_cells as f64 * v / 100.0).round() as u32).max(1));
    }
    s.parse::<u32>().ok().filter(|v| *v > 0)
}

fn parse_kitty_ctrl(s: &str) -> HashMap<String, String> {
    s.split(',')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Harness {
        filter: Filter,
        events: Arc<Mutex<Vec<StreamEvent>>>,
        replies: Arc<Mutex<Vec<String>>>,
        store: Arc<ImageStore>,
    }

    fn harness_with(images: bool, max_capture: usize) -> Harness {
        let events = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(Vec::new()));
        let store = ImageStore::new();
        let (e2, r2) = (events.clone(), replies.clone());
        let ctx = StreamContext {
            store: store.clone(),
            cell_info: Arc::new(|| CellInfo { cell_w: 8, cell_h: 16, cols: 80, rows: 24 }),
            on_event: Arc::new(move |e| e2.lock().unwrap().push(e)),
            reply: Arc::new(move |b| r2.lock().unwrap().push(String::from_utf8_lossy(&b).into_owned())),
            images,
            max_capture,
        };
        Harness { filter: Filter::new(ctx), events, replies, store }
    }

    fn harness() -> Harness {
        harness_with(true, DEFAULT_MAX_CAPTURE)
    }

    fn run_whole(h: &mut Harness, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        h.filter.filter(input, &mut out);
        out
    }

    fn run_bytewise(h: &mut Harness, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for b in input {
            h.filter.filter(std::slice::from_ref(b), &mut out);
        }
        out
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn png_2x2() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 200, 30, 255]));
        let mut v = Vec::new();
        img.write_to(&mut Cursor::new(&mut v), image::ImageFormat::Png).unwrap();
        v
    }

    fn has_placeholder(out: &[u8]) -> bool {
        String::from_utf8_lossy(out).contains(crate::images::PLACEHOLDER)
    }

    #[test]
    fn ordinary_streams_pass_through_unchanged_at_any_split() {
        let samples: &[&[u8]] = &[
            b"plain text\r\n",
            b"\x1b[31mred\x1b[0m \x1b[2J\x1b[H",
            b"\x1b]0;a title\x07after",
            b"\x1b]2;title\x1b\\after",
            b"\x1bP$qm\x1b\\tail",
            b"\x1b_Xsome apc\x1b\\tail",
            b"\x1b]52;c;aGVsbG8=\x07",
            b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
            b"\x1b7\x1b8\x1bD",
            "中文\u{1F600}".as_bytes(),
        ];
        for s in samples {
            let whole = run_whole(&mut harness(), s);
            let bytewise = run_bytewise(&mut harness(), s);
            assert_eq!(whole, *s, "whole: {:?}", String::from_utf8_lossy(s));
            assert_eq!(bytewise, *s, "bytewise: {:?}", String::from_utf8_lossy(s));
        }
    }

    #[test]
    fn aborted_string_followed_by_new_sequence() {
        let mut h = harness();
        let out = run_whole(&mut h, b"\x1b]7;file:///x\x1b[31mred");
        // the OSC was cancelled by the CSI; the CSI and text survive
        assert_eq!(out, b"\x1b[31mred");
        assert!(h.events.lock().unwrap().is_empty());
    }

    #[test]
    fn osc7_reports_cwd_and_is_forwarded() {
        let mut h = harness();
        let seq = b"\x1b]7;file://host/home/a%20b/c\x07";
        let out = run_bytewise(&mut h, seq);
        assert_eq!(out, b"\x1b]7;file://host/home/a%20b/c\x07");
        assert_eq!(*h.events.lock().unwrap(), vec![StreamEvent::Cwd("/home/a b/c".into())]);
    }

    #[test]
    fn osc7_windows_path_and_conemu_cwd() {
        assert_eq!(parse_osc7("file:///C:/Users/me/My%20Docs").as_deref(), Some("C:/Users/me/My Docs"));
        assert_eq!(parse_osc7("file://pc/").as_deref(), Some("/"));
        assert_eq!(parse_osc7("http://x/y"), None);
        let mut h = harness();
        run_whole(&mut h, b"\x1b]9;9;\"C:\\Users\\me\"\x1b\\");
        assert_eq!(*h.events.lock().unwrap(), vec![StreamEvent::Cwd("C:\\Users\\me".into())]);
    }

    #[test]
    fn osc133_marks() {
        let mut h = harness();
        run_whole(&mut h, b"\x1b]133;A\x07\x1b]133;D;3\x07\x1b]133;D\x07");
        assert_eq!(
            *h.events.lock().unwrap(),
            vec![StreamEvent::PromptStart, StreamEvent::CommandFinished(Some(3)), StreamEvent::CommandFinished(None)]
        );
    }

    #[test]
    fn sixel_becomes_placeholders_and_is_split_safe() {
        let seq = b"before\x1bPq#1;2;100;0;0#1!20~-#1!20~\x1b\\after";
        let mut a = harness();
        let whole = run_whole(&mut a, seq);
        let mut b = harness();
        let bytewise = run_bytewise(&mut b, seq);
        assert_eq!(whole, bytewise, "chunking must not change the result");
        assert!(has_placeholder(&whole));
        assert!(whole.starts_with(b"before") && whole.ends_with(b"after"));
        assert!(!whole.windows(2).any(|w| w == b"q#"), "sixel body must not leak");
        assert_eq!(a.store.len(), 1);
        // 20 px wide / 8 = 3 cols; 12 px tall / 16 = 1 row
        let p = a.store.get(1).unwrap();
        assert_eq!((p.cols, p.rows), (3, 1));
    }

    #[test]
    fn sixel_with_params_and_images_disabled() {
        let mut h = harness();
        let out = run_whole(&mut h, b"\x1bP0;1;0q#1;2;0;100;0#1~\x1b\\");
        assert!(has_placeholder(&out));
        let mut off = harness_with(false, DEFAULT_MAX_CAPTURE);
        let seq = b"\x1bP0;1;0q#1~\x1b\\";
        assert_eq!(run_whole(&mut off, seq), seq, "forwarded untouched when images are off");
    }

    #[test]
    fn iterm2_png() {
        let seq = format!("\x1b]1337;File=inline=1;width=4;height=2:{}\x07", b64(&png_2x2()));
        let mut h = harness();
        let out = run_bytewise(&mut h, seq.as_bytes());
        assert!(has_placeholder(&out));
        let p = h.store.get(1).unwrap();
        assert_eq!((p.cols, p.rows), (4, 2));
        assert_eq!((p.data.width, p.data.height), (2, 2));
        assert_eq!(&p.data.rgba[..4], &[10, 200, 30, 255]);
        // not inline -> ignored, nothing drawn
        let mut h2 = harness();
        let out = run_whole(&mut h2, format!("\x1b]1337;File=name=a;inline=0:{}\x07", b64(&png_2x2())).as_bytes());
        assert!(out.is_empty());
        // other 1337 commands are forwarded
        let mut h3 = harness();
        assert_eq!(run_whole(&mut h3, b"\x1b]1337;SetMark\x07"), b"\x1b]1337;SetMark\x07");
    }

    #[test]
    fn iterm2_dimension_specs() {
        assert_eq!(parse_dim(Some("10"), 8, 80), Some(10));
        assert_eq!(parse_dim(Some("100px"), 8, 80), Some(13));
        assert_eq!(parse_dim(Some("50%"), 8, 80), Some(40));
        assert_eq!(parse_dim(Some("auto"), 8, 80), None);
        assert_eq!(parse_dim(None, 8, 80), None);
    }

    #[test]
    fn kitty_raw_rgba_transmit_and_display_with_reply() {
        let px: Vec<u8> = (0..16).collect(); // 2x2 RGBA
        let seq = format!("\x1b_Ga=T,f=32,s=2,v=2,i=5,c=6,r=3;{}\x1b\\", b64(&px));
        let mut h = harness();
        let out = run_bytewise(&mut h, seq.as_bytes());
        assert!(has_placeholder(&out));
        let p = h.store.get(1).unwrap();
        assert_eq!((p.cols, p.rows), (6, 3));
        assert_eq!(p.data.rgba, px);
        assert_eq!(*h.replies.lock().unwrap(), vec!["\x1b_Gi=5;OK\x1b\\".to_string()]);
        assert!(h.store.get_kitty(5).is_some());
    }

    #[test]
    fn kitty_chunked_rgb_png_and_zlib() {
        // chunked raw RGB (2x1): m=1 then m=0
        let rgb = [255u8, 0, 0, 0, 255, 0];
        let b = b64(&rgb);
        let (a, c) = b.split_at(4);
        let mut h = harness();
        let s = format!("\x1b_Ga=T,f=24,s=2,v=1,i=9,q=1,m=1;{a}\x1b\\\x1b_Gm=0;{c}\x1b\\");
        let out = run_bytewise(&mut h, s.as_bytes());
        assert!(has_placeholder(&out));
        assert_eq!(h.store.get(1).unwrap().data.rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
        assert!(h.replies.lock().unwrap().is_empty(), "q=1 suppresses OK");

        // PNG
        let mut h = harness();
        let s = format!("\x1b_Ga=T,f=100,i=2;{}\x1b\\", b64(&png_2x2()));
        assert!(has_placeholder(&run_whole(&mut h, s.as_bytes())));

        // zlib-compressed raw
        let raw = vec![7u8; 16];
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
        let mut h = harness();
        let s = format!("\x1b_Ga=T,f=32,s=2,v=2,o=z,i=3;{}\x1b\\", b64(&z));
        assert!(has_placeholder(&run_whole(&mut h, s.as_bytes())));
        assert_eq!(h.store.get(1).unwrap().data.rgba, raw);
    }

    #[test]
    fn kitty_put_delete_query_and_errors() {
        let px = vec![1u8; 16];
        let mut h = harness();
        run_whole(&mut h, format!("\x1b_Ga=t,f=32,s=2,v=2,i=4,q=2;{}\x1b\\", b64(&px)).as_bytes());
        assert!(h.store.is_empty(), "transmit-only does not display");
        let out = run_whole(&mut h, b"\x1b_Ga=p,i=4,c=2,r=2,q=2\x1b\\");
        assert!(has_placeholder(&out));
        assert_eq!(h.store.len(), 1);
        run_whole(&mut h, b"\x1b_Ga=d,d=i,i=4\x1b\\");
        assert!(h.store.is_empty());

        let mut h = harness();
        run_whole(&mut h, b"\x1b_Ga=q,i=31,f=24,s=1,v=1;AAAA\x1b\\");
        assert_eq!(*h.replies.lock().unwrap(), vec!["\x1b_Gi=31;OK\x1b\\".to_string()]);

        let mut h = harness();
        run_whole(&mut h, b"\x1b_Ga=T,t=f,i=8;L2V0Yy9wYXNzd2Q=\x1b\\");
        let r = h.replies.lock().unwrap().clone();
        assert!(r[0].contains("i=8;EINVAL"), "{r:?}");
        assert!(h.store.is_empty(), "file transmission is refused");

        let mut h = harness();
        run_whole(&mut h, b"\x1b_Ga=T,f=32,s=2,v=2,i=1;AAAA\x1b\\");
        assert!(h.replies.lock().unwrap()[0].contains("EINVAL"), "size mismatch reported");
    }

    #[test]
    fn kitty_delete_variants_and_placement_ids() {
        let px = vec![9u8; 16];
        let mut h = harness();
        run_whole(&mut h, format!("\x1b_Ga=t,f=32,s=2,v=2,i=4,q=2;{}\x1b\\", b64(&px)).as_bytes());
        run_whole(&mut h, b"\x1b_Ga=p,i=4,p=1,q=2\x1b\\");
        run_whole(&mut h, b"\x1b_Ga=p,i=4,p=2,q=2\x1b\\");
        assert_eq!(h.store.len(), 2);
        // re-using p=1 replaces that placement instead of adding a third
        run_whole(&mut h, b"\x1b_Ga=p,i=4,p=1,q=2\x1b\\");
        assert_eq!(h.store.len(), 2);
        // delete only placement 2 (lowercase keeps the bitmap)
        run_whole(&mut h, b"\x1b_Ga=d,d=i,i=4,p=2\x1b\\");
        assert_eq!(h.store.len(), 1);
        // lowercase `a`: all placements go, bitmap stays
        run_whole(&mut h, b"\x1b_Ga=d,d=a\x1b\\");
        assert!(h.store.is_empty());
        assert!(h.store.get_kitty(4).is_some());
        run_whole(&mut h, b"\x1b_Ga=p,i=4,q=2\x1b\\");
        assert_eq!(h.store.len(), 1, "bitmap survived for a later put");
        // uppercase `I` frees the bitmap too
        run_whole(&mut h, b"\x1b_Ga=d,d=I,i=4\x1b\\");
        assert!(h.store.is_empty() && h.store.get_kitty(4).is_none());
    }

    #[test]
    fn osc133_a_marks_are_reported_with_stream_offsets() {
        let mut h = harness();
        let mut out = Vec::new();
        h.filter.filter(b"ab\x1b]133;A\x07cd", &mut out);
        let marks = h.filter.take_marks();
        assert_eq!(marks.len(), 1);
        assert_eq!(&out[..marks[0]], b"ab\x1b]133;A\x07", "mark sits right after the sequence");
        assert!(h.filter.take_marks().is_empty(), "taking clears them");
        // other 133 subcommands do not mark
        let mut out = Vec::new();
        h.filter.filter(b"\x1b]133;B\x07\x1b]133;D;0\x07", &mut out);
        assert!(h.filter.take_marks().is_empty());
    }

    #[test]
    fn kitty_crop_parameters() {
        // 4x2 raw RGBA, crop the right half (x=2,w=2): placement is 2x2 px
        let px: Vec<u8> = (0..32).collect();
        let mut h = harness();
        run_whole(&mut h, format!("\x1b_Ga=T,f=32,s=4,v=2,x=2,y=0,w=2,h=2,q=2;{}\x1b\\", b64(&px)).as_bytes());
        let p = h.store.get(1).unwrap();
        assert_eq!((p.data.width, p.data.height), (2, 2));
        assert_eq!(&p.data.rgba[..4], &[8, 9, 10, 11], "starts at pixel (2,0)");
    }

    #[test]
    fn oversized_captures_are_discarded_not_buffered() {
        let mut h = harness_with(true, 64);
        let big = format!("\x1bPq{}\x1b\\tail", "~".repeat(10_000));
        let out = run_bytewise(&mut h, big.as_bytes());
        assert_eq!(out, b"tail");
        assert!(h.store.is_empty());
    }

    #[test]
    fn multi_row_image_keeps_its_id_on_every_row() {
        use crate::session::TermSize;
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{Config, Term};
        use alacritty_terminal::vte::ansi::Processor;
        // 16x40 px -> 2 columns x 3 rows
        let mut h = harness();
        let out = run_whole(&mut h, b"\x1bPq#1;2;100;0;0#1!16~-#1!16~-#1!16~-#1!16~-#1!16~-#1!16~-#1!16~\x1b\\");
        let mut term = Term::new(Config::default(), &TermSize::new(20, 8), VoidListener);
        let mut p: Processor = Processor::new();
        p.advance(&mut term, &out);
        let snap = crate::snapshot::build_snapshot(&term, &crate::theme::Theme::default(), Default::default(), Default::default());
        let placement = h.store.get(1).unwrap();
        assert_eq!((placement.cols, placement.rows), (2, 3));
        assert_eq!(snap.tiles.len(), 6, "every row must carry tiles: {:?}", snap.tiles);
        for t in &snap.tiles {
            assert_eq!(t.id, 1);
            assert_eq!((t.row as u32, t.col as u32), (t.tile_row, t.tile_col), "tile maps to its own cell");
        }
    }

    #[test]
    fn placeholder_layout_in_a_real_terminal() {
        use crate::session::TermSize;
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{Config, Term};
        use alacritty_terminal::vte::ansi::Processor;
        let mut h = harness();
        let out = run_whole(&mut h, b"ab\x1bPq#1;2;100;0;0#1!20~-#1!20~\x1b\\cd");
        let mut term = Term::new(Config::default(), &TermSize::new(20, 8), VoidListener);
        let mut p: Processor = Processor::new();
        p.advance(&mut term, &out);
        let snap = crate::snapshot::build_snapshot(
            &term,
            &crate::theme::Theme::default(),
            Default::default(),
            Default::default(),
        );
        // image is 20x12px -> 3 cols x 1 row, drawn at col 2 of row 0; cursor lands on the next line
        let tiles: Vec<_> = snap.tiles.iter().map(|t| (t.row, t.col, t.tile_row, t.tile_col)).collect();
        assert_eq!(tiles, vec![(0, 2, 0, 0), (0, 3, 0, 1), (0, 4, 0, 2)]);
        assert_eq!(snap.line_text(0), "ab");
        assert_eq!(snap.line_text(1), "cd", "text after the image starts below it");
    }

    #[test]
    fn sgr_blink_is_rewritten_and_everything_else_untouched() {
        let mark = "58;2;78;73;85";
        assert_eq!(rewrite_sgr(b"5").unwrap(), format!("\x1b[{mark}m").into_bytes());
        assert_eq!(rewrite_sgr(b"1;5;31").unwrap(), format!("\x1b[1;31;{mark}m").into_bytes());
        assert_eq!(rewrite_sgr(b"6").unwrap(), format!("\x1b[{mark}m").into_bytes());
        assert_eq!(rewrite_sgr(b"25").unwrap(), b"\x1b[59m".to_vec());
        // 256-colour / truecolor arguments that happen to contain 5 are not blink
        assert!(rewrite_sgr(b"38;5;5").is_none());
        assert!(rewrite_sgr(b"48;5;5;1").is_none());
        assert!(rewrite_sgr(b"38;2;5;5;5").is_none());
        assert!(rewrite_sgr(b"58;5;5").is_none());
        assert!(rewrite_sgr(b"4:3").is_none());
        assert!(rewrite_sgr(b"38:2::5:5:5").is_none());
        assert!(rewrite_sgr(b"0").is_none());
        assert!(rewrite_sgr(b"1;31").is_none());
        // a blink code after a 256-colour argument is still found
        assert_eq!(rewrite_sgr(b"38;5;5;5").unwrap(), format!("\x1b[38;5;5;{mark}m").into_bytes());
    }

    #[test]
    fn csi_sequences_pass_through_at_any_split() {
        let samples: &[&[u8]] = &[
            b"\x1b[2J\x1b[H\x1b[?25l\x1b[?1049h",
            b"\x1b[31;1mred\x1b[0m",
            b"\x1b[38;5;196mx\x1b[48;2;1;2;3my",
            b"\x1b[>1u\x1b[<u\x1b[1;5A\x1b[6n",
            b"\x1b[ q\x1b[3 q",
        ];
        for s in samples {
            assert_eq!(run_whole(&mut harness(), s), *s);
            assert_eq!(run_bytewise(&mut harness(), s), *s);
        }
        // a split blink sequence is rewritten the same way
        let a = run_whole(&mut harness(), b"\x1b[5mx");
        let b = run_bytewise(&mut harness(), b"\x1b[5mx");
        assert_eq!(a, b);
        assert_eq!(a, b"\x1b[58;2;78;73;85mx");
    }

    #[test]
    fn blink_cells_reach_the_snapshot() {
        use crate::session::TermSize;
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{Config, Term};
        use alacritty_terminal::vte::ansi::Processor;
        let mut h = harness();
        let out = run_whole(&mut h, b"A\x1b[5mB\x1b[1;31mC\x1b[25mD\x1b[38;5;5mE");
        let mut term = Term::new(Config::default(), &TermSize::new(20, 3), VoidListener);
        let mut p: Processor = Processor::new();
        p.advance(&mut term, &out);
        let snap = crate::snapshot::build_snapshot(&term, &crate::theme::Theme::default(), Default::default(), Default::default());
        let runs = &snap.lines[0].runs;
        let by_text = |t: &str| runs.iter().find(|r| r.text == t).unwrap_or_else(|| panic!("run {t}: {runs:?}"));
        assert!(!by_text("A").blink);
        assert!(by_text("B").blink);
        assert!(by_text("C").blink && by_text("C").bold, "blink persists through other SGR");
        assert!(!by_text("D").blink, "SGR 25 turns it off");
        assert!(!by_text("E").blink, "38;5;5 is a colour, not blink");
    }
}
