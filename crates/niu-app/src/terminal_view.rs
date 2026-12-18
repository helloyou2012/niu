//! One terminal tab: owns a [`Session`], translates gpui input into terminal input and
//! hosts the custom grid element plus overlays (search, paste confirmation, exit notice).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, rgb, rgba, App, Bounds, ClipboardItem, Context, CursorStyle,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton as GpuiButton,
    KeyUpEvent, ModifiersChangedEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, ScrollDelta, ScrollEvent,
    SharedString, Subscription, Task, UTF16Selection, Window,
};
use niu_term::mouse::{MouseAction, MouseButton};
use niu_term::scroll::ScrollAccumulator;
use niu_term::session::{EventHandler, SearchStatus};
use niu_term::shell::ShellSpec;
use niu_term::url::is_safe_url;
use niu_term::{
    Config, GridPos, KeyKind, Mods, SelectionKind, Session, SessionEvent, SessionOptions, Theme,
};

use crate::actions::*;
use crate::convert::{hsla, key_event, mods, shade};
use crate::terminal_element::TerminalElement;

const BLINK_INTERVAL: Duration = Duration::from_millis(530);
const SEARCH_REFRESH_EVERY: Duration = Duration::from_millis(250);
const MAX_AUTOSCROLL_LINES: i32 = 6;

pub enum TerminalEvent {
    TitleChanged,
    /// This pane received keyboard focus.
    Focused,
    /// Ctrl+Shift+drag started on this pane: the workspace takes over to move it.
    PaneDragStart,
    /// The tab should be closed (shell exited normally or the user dismissed the exit notice).
    Close,
}

/// Geometry published by the element on each paint; used to map mouse positions to cells.
#[derive(Clone, Copy)]
pub struct Layout {
    pub origin: Point<Pixels>,
    pub cell_w: f32,
    pub line_h: f32,
    pub cols: usize,
    pub rows: usize,
    pub cursor_bounds: Bounds<Pixels>,
    /// Whole element bounds (pane rectangle), used for split-pane navigation and resizing.
    pub bounds: Bounds<Pixels>,
}

struct SearchUi {
    query: String,
    case_sensitive: bool,
    regex: bool,
}

pub struct TerminalView {
    focus_handle: FocusHandle,
    pub(crate) session: Arc<Session>,
    pub(crate) config: Config,
    pub(crate) theme: Theme,
    pub(crate) font_size: f32,
    /// Verified monospace family (see `niu_term::fonts`).
    pub(crate) font_family: SharedString,
    default_title: SharedString,
    title: SharedString,
    pub(crate) layout: Option<Layout>,
    selecting: bool,
    reporting_button: Option<MouseButton>,
    last_reported: Option<GridPos>,
    scroll: ScrollAccumulator,
    pub(crate) cursor_visible: bool,
    /// Phase of the SGR 5 text-blink timer, and whether the last frame had blinking text.
    pub(crate) text_blink_on: bool,
    pub(crate) has_blink: bool,
    pub(crate) bell: bool,
    exited: Option<i32>,
    last_exit: Option<i32>,
    prev_mods: Mods,
    /// Placement id -> GPU-ready bitmap (see `terminal_element`).
    pub(crate) image_cache: HashMap<u32, Arc<RenderImage>>,
    search: Option<SearchUi>,
    search_status: SearchStatus,
    last_search_refresh: Instant,
    pending_paste: Option<String>,
    pub(crate) ime_marked: Option<String>,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A started shell session, created before the view so spawn failures can be reported
/// without constructing a half-initialised entity.
pub struct Started {
    session: Arc<Session>,
    rx: async_channel::Receiver<SessionEvent>,
    default_title: SharedString,
}

fn event_channel() -> (EventHandler, async_channel::Receiver<SessionEvent>) {
    let (tx, rx) = async_channel::unbounded::<SessionEvent>();
    let handler: EventHandler = Arc::new(move |event: SessionEvent| {
        let _ = tx.try_send(event);
    });
    (handler, rx)
}

fn title_of(shell: &ShellSpec) -> SharedString {
    std::path::Path::new(&shell.program)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "terminal".into())
        .into()
}

pub fn start(config: &Config, theme: &Theme, shell: &ShellSpec, cwd: Option<PathBuf>) -> std::io::Result<Started> {
    let (handler, rx) = event_channel();
    let mut opts = SessionOptions::from_config(config, shell.clone(), 80, 24, 8, 16);
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        opts.working_directory = Some(dir);
    }
    let session = Session::spawn(opts, theme.clone(), handler)?;
    Ok(Started { session, rx, default_title: title_of(shell) })
}

impl Started {
    /// Re-homes a running session (e.g. a tab moved to another window) onto a fresh event
    /// channel. The previous view must be dropped by the caller.
    pub fn adopt(session: Arc<Session>, title: SharedString) -> Self {
        let (handler, rx) = event_channel();
        session.set_handler(handler);
        Self { session, rx, default_title: title }
    }
}

impl TerminalView {
    pub fn new(
        started: Started,
        config: &Config,
        theme: Theme,
        font_family: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Started { session, rx, default_title } = started;
        let focus_handle = cx.focus_handle();
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.on_focus_in(&focus_handle, window, |this, _window, cx| {
            this.session.focus_changed(true);
            this.reset_blink(cx);
            cx.emit(TerminalEvent::Focused);
        }));
        subscriptions.push(cx.on_focus_out(&focus_handle, window, |this, _event, _window, cx| {
            this.session.focus_changed(false);
            this.cursor_visible = true;
            cx.notify();
        }));

        // Pump session events (delivered from the PTY thread) onto the UI thread.
        let pump = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this.update_in(cx, |this, window, cx| this.on_session_event(event, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        });
        // Cursor blink.
        let blink = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(BLINK_INTERVAL).await;
            let ok = this.update_in(cx, |this, window, cx| {
                let mut redraw = false;
                if this.config.terminal.cursor_blink && this.focus_handle.is_focused(window) {
                    this.cursor_visible = !this.cursor_visible;
                    redraw = true;
                }
                if this.has_blink {
                    this.text_blink_on = !this.text_blink_on;
                    redraw = true;
                } else {
                    this.text_blink_on = true;
                }
                if redraw {
                    cx.notify();
                }
            });
            if ok.is_err() {
                break;
            }
        });

        Self {
            focus_handle,
            session,
            config: config.clone(),
            theme,
            font_size: config.font.size,
            font_family: font_family.into(),
            default_title: default_title.clone(),
            title: default_title,
            layout: None,
            selecting: false,
            reporting_button: None,
            last_reported: None,
            scroll: ScrollAccumulator::default(),
            cursor_visible: true,
            text_blink_on: true,
            has_blink: false,
            bell: false,
            exited: None,
            last_exit: None,
            prev_mods: Mods::NONE,
            image_cache: HashMap::new(),
            search: None,
            search_status: SearchStatus::default(),
            last_search_refresh: Instant::now(),
            pending_paste: None,
            ime_marked: None,
            _subscriptions: subscriptions,
            _tasks: vec![pump, blink],
        }
    }

    pub(crate) fn focus_handle_is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    pub(crate) fn focus_handle_clone(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn pane_bounds(&self) -> Option<Bounds<Pixels>> {
        self.layout.map(|l| l.bounds)
    }

    pub fn session(&self) -> Arc<Session> {
        self.session.clone()
    }

    /// Exit code of the last finished command, if the shell reports it (OSC 133;D).
    pub fn last_exit(&self) -> Option<i32> {
        self.last_exit
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn apply_config(&mut self, config: &Config, theme: Theme, font_family: String, cx: &mut Context<Self>) {
        self.config = config.clone();
        self.font_family = font_family.into();
        self.theme = theme.clone();
        self.font_size = config.font.size;
        self.session.set_theme(theme);
        self.session.set_alt_sends_escape(config.terminal.alt_sends_escape);
        self.session.set_bold_is_bright(config.terminal.bold_is_bright);
        self.session.set_min_contrast(config.terminal.minimum_contrast);
        cx.notify();
    }

    fn reset_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        cx.notify();
    }

    // ----- session events -----------------------------------------------------------------

    fn on_session_event(&mut self, event: SessionEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Wakeup => {
                if self.search.is_some() && self.last_search_refresh.elapsed() > SEARCH_REFRESH_EVERY {
                    self.last_search_refresh = Instant::now();
                    self.search_status = self.session.search_refresh();
                }
                cx.notify();
            }
            SessionEvent::Title(t) => {
                let t = t.trim();
                self.title = if t.is_empty() { self.default_title.clone() } else { t.to_string().into() };
                cx.emit(TerminalEvent::TitleChanged);
            }
            SessionEvent::ResetTitle => {
                self.title = self.default_title.clone();
                cx.emit(TerminalEvent::TitleChanged);
            }
            SessionEvent::Bell => {
                self.bell = true;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(140)).await;
                    this.update(cx, |this, cx| {
                        this.bell = false;
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            SessionEvent::CursorBlinkingChange => cx.notify(),
            SessionEvent::Cwd(_) | SessionEvent::PromptStart => {}
            SessionEvent::CommandFinished(code) => {
                self.last_exit = code;
                cx.emit(TerminalEvent::TitleChanged); // refresh the tab's failure marker
            }
            SessionEvent::ClipboardStore(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            SessionEvent::ClipboardLoad(format) => {
                let text = cx.read_from_clipboard().and_then(|i| i.text()).unwrap_or_default();
                self.session.write_bytes(format(&text).into_bytes());
            }
            SessionEvent::ChildExit(code) => {
                self.exited = Some(code);
                if code == 0 {
                    cx.emit(TerminalEvent::Close);
                }
                cx.notify();
            }
            SessionEvent::Exit => {
                if self.exited.is_none() {
                    cx.emit(TerminalEvent::Close);
                }
            }
        }
    }

    // ----- coordinates ---------------------------------------------------------------------

    fn grid_pos(&self, p: Point<Pixels>) -> Option<(GridPos, bool)> {
        let l = self.layout?;
        let x = f32::from(p.x - l.origin.x);
        let y = f32::from(p.y - l.origin.y);
        let col = (x / l.cell_w).floor().clamp(0.0, l.cols.saturating_sub(1) as f32) as usize;
        let row = (y / l.line_h).floor().clamp(0.0, l.rows.saturating_sub(1) as f32) as usize;
        let right_half = (x - col as f32 * l.cell_w) > l.cell_w / 2.0;
        Some((GridPos { col, row }, right_half))
    }

    // ----- text input ----------------------------------------------------------------------

    fn input_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.pending_paste.is_some() || self.exited.is_some() {
            return;
        }
        if let Some(s) = self.search.as_mut() {
            s.query.extend(text.chars().filter(|c| !c.is_control()));
            self.run_search();
            cx.notify();
            return;
        }
        self.session.send_text(text);
        self.reset_blink(cx);
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let m = mods(&ks.modifiers);

        // Modal states first.
        if let Some(text) = self.pending_paste.take() {
            match ks.key.as_str() {
                "enter" | "y" => self.session.paste(&text),
                "escape" | "n" => {}
                _ => self.pending_paste = Some(text),
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(code) = self.exited {
            if ks.key == "enter" || ks.key == "escape" {
                cx.emit(TerminalEvent::Close);
            }
            let _ = code;
            cx.stop_propagation();
            return;
        }
        if self.search.is_some() {
            // Only swallow keys the search bar handles; printable keys must still reach the
            // input handler (`replace_text_in_range`) so they are appended to the query.
            if self.search_key(ev, cx) {
                cx.stop_propagation();
            }
            return;
        }

        // Ctrl+C copies when there is a selection (Windows Terminal behaviour), else SIGINT.
        if ks.key == "c" && m.ctrl && !m.shift && !m.alt && self.session.has_selection() {
            self.copy_selection(cx);
            self.session.selection_clear();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ev.prefer_character_input {
            return; // AltGr and friends: the platform will deliver text.
        }
        let kind = if ev.is_held { KeyKind::Repeat } else { KeyKind::Press };
        if let Some(kev) = key_event(ks, kind) {
            if self.session.send_key_event(&kev) {
                self.reset_blink(cx);
                cx.stop_propagation();
            }
        }
        // Everything else (plain printable keys, IME) arrives through `EntityInputHandler`.
    }

    fn on_modifiers(&mut self, ev: &ModifiersChangedEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        let now = mods(&ev.modifiers);
        self.session.modifiers_changed(self.prev_mods, now);
        self.prev_mods = now;
    }

    fn on_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.exited.is_some() || self.search.is_some() || self.pending_paste.is_some() {
            return;
        }
        if !self.session.wants_key_release() {
            return;
        }
        if let Some(kev) = key_event(&ev.keystroke, KeyKind::Release) {
            if self.session.send_key_event(&kev) {
                cx.stop_propagation();
            }
        }
    }

    /// Returns `true` if the key was consumed by the search bar.
    fn search_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        let Some(s) = self.search.as_mut() else { return false };
        match ks.key.as_str() {
            "escape" => {
                self.close_search(cx);
                return true;
            }
            "enter" => {
                self.search_status = self.session.search_step(!ks.modifiers.shift);
            }
            "backspace" => {
                s.query.pop();
                self.run_search();
            }
            "c" if ks.modifiers.alt => {
                s.case_sensitive = !s.case_sensitive;
                self.run_search();
            }
            "r" if ks.modifiers.alt => {
                s.regex = !s.regex;
                self.run_search();
            }
            "v" if ks.modifiers.control => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    s.query.extend(t.chars().filter(|c| !c.is_control()));
                    self.run_search();
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn run_search(&mut self) {
        if let Some(s) = &self.search {
            self.search_status = self.session.search_set(&s.query, s.case_sensitive, s.regex);
        }
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.search_status = SearchStatus::default();
        self.session.search_clear();
        cx.notify();
    }

    // ----- mouse ---------------------------------------------------------------------------

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        if ev.button == GpuiButton::Left && ev.modifiers.control && ev.modifiers.shift && !ev.modifiers.alt {
            cx.emit(TerminalEvent::PaneDragStart);
            return;
        }
        let Some((pos, right_half)) = self.grid_pos(ev.position) else { return };
        let m = mods(&ev.modifiers);

        if ev.button == GpuiButton::Left && ev.modifiers.control && self.config.terminal.ctrl_click_opens_links {
            if let Some(url) = self.session.url_at(pos) {
                if is_safe_url(&url) {
                    cx.open_url(&url);
                } else {
                    log::warn!("refusing to open unsafe URL scheme: {url}");
                }
                return;
            }
        }

        let button = match ev.button {
            GpuiButton::Left => MouseButton::Left,
            GpuiButton::Middle => MouseButton::Middle,
            GpuiButton::Right => MouseButton::Right,
            _ => return,
        };
        if self.session.mouse_report(button, MouseAction::Press, pos, m) {
            self.reporting_button = Some(button);
            self.last_reported = Some(pos);
            return;
        }

        match button {
            MouseButton::Left => {
                if ev.modifiers.shift && self.session.has_selection() {
                    self.session.selection_update(pos, right_half);
                } else {
                    let kind = match ev.click_count {
                        0 | 1 => {
                            if ev.modifiers.alt { SelectionKind::Block } else { SelectionKind::Simple }
                        }
                        2 => SelectionKind::Word,
                        _ => SelectionKind::Line,
                    };
                    self.session.selection_start(kind, pos, right_half);
                }
                self.selecting = true;
            }
            MouseButton::Middle => self.paste_clipboard(cx),
            MouseButton::Right => match self.config.terminal.right_click {
                niu_term::config::RightClick::CopyOrPaste => {
                    if self.session.has_selection() {
                        self.copy_selection(cx);
                        self.session.selection_clear();
                    } else {
                        self.paste_clipboard(cx);
                    }
                }
                niu_term::config::RightClick::Paste => self.paste_clipboard(cx),
                niu_term::config::RightClick::Ignore => {}
            },
            _ => {}
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        let Some((pos, right_half)) = self.grid_pos(ev.position) else { return };
        let m = mods(&ev.modifiers);

        if self.selecting && ev.pressed_button == Some(GpuiButton::Left) {
            // Auto-scroll when dragging past the top/bottom edge.
            let top = f32::from(layout.origin.y);
            let bottom = top + layout.rows as f32 * layout.line_h;
            let y = f32::from(ev.position.y);
            if y < top {
                let n = (((top - y) / layout.line_h).ceil() as i32).clamp(1, MAX_AUTOSCROLL_LINES);
                self.session.scroll_lines(n);
            } else if y > bottom {
                let n = (((y - bottom) / layout.line_h).ceil() as i32).clamp(1, MAX_AUTOSCROLL_LINES);
                self.session.scroll_lines(-n);
            }
            self.session.selection_update(pos, right_half);
            cx.notify();
            return;
        }

        let button = self.reporting_button.unwrap_or(MouseButton::None);
        if self.last_reported != Some(pos) || self.reporting_button.is_some() && self.last_reported != Some(pos) {
            if self.session.mouse_report(button, MouseAction::Motion, pos, m) {
                self.last_reported = Some(pos);
            }
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting_button.take() {
            if let Some((pos, _)) = self.grid_pos(ev.position) {
                self.session.mouse_report(button, MouseAction::Release, pos, mods(&ev.modifiers));
            }
            return;
        }
        if self.selecting {
            self.selecting = false;
            if self.config.terminal.copy_on_select {
                self.copy_selection(cx);
            }
            cx.notify();
        }
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        let lines = match ev.delta {
            ScrollDelta::Pixels(p) => self.scroll.push_pixels(f32::from(p.y), layout.line_h),
            ScrollDelta::Lines(l) => self.scroll.push_lines(l.y * self.config.terminal.scroll_lines),
        };
        if lines != 0 {
            let pos = self.grid_pos(ev.position).map(|p| p.0).unwrap_or(GridPos { col: 0, row: 0 });
            self.session.wheel(lines, pos, mods(&ev.modifiers));
            cx.notify();
        }
        cx.stop_propagation();
    }

    // ----- clipboard & actions -------------------------------------------------------------

    fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.session.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) else { return };
        if self.config.terminal.confirm_multiline_paste && self.session.paste_needs_confirmation(&text) {
            self.pending_paste = Some(text);
            cx.notify();
        } else {
            self.session.paste(&text);
        }
    }

    pub fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }
    pub fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard(cx);
    }
    pub fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.session.select_all();
        cx.notify();
    }
    pub fn find(&mut self, _: &Find, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.search = Some(SearchUi { query: String::new(), case_sensitive: false, regex: false });
        }
        cx.notify();
    }
    pub fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.font_size = (self.font_size + 1.0).min(72.0);
        cx.notify();
    }
    pub fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.font_size = (self.font_size - 1.0).max(6.0);
        cx.notify();
    }
    pub fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        self.font_size = self.config.font.size;
        cx.notify();
    }
    pub fn scroll_page_up(&mut self, _: &ScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.session.scroll_page_up();
        cx.notify();
    }
    pub fn scroll_page_down(&mut self, _: &ScrollPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.session.scroll_page_down();
        cx.notify();
    }
    pub fn scroll_to_top(&mut self, _: &ScrollToTop, _: &mut Window, cx: &mut Context<Self>) {
        self.session.scroll_to_top();
        cx.notify();
    }
    pub fn scroll_to_bottom(&mut self, _: &ScrollToBottom, _: &mut Window, cx: &mut Context<Self>) {
        self.session.scroll_to_bottom();
        cx.notify();
    }
    pub fn prev_prompt(&mut self, _: &PrevPrompt, _: &mut Window, cx: &mut Context<Self>) {
        self.session.jump_prompt(true);
        cx.notify();
    }
    pub fn next_prompt(&mut self, _: &NextPrompt, _: &mut Window, cx: &mut Context<Self>) {
        self.session.jump_prompt(false);
        cx.notify();
    }
    pub fn clear_scrollback(&mut self, _: &ClearScrollback, _: &mut Window, cx: &mut Context<Self>) {
        self.session.clear_scrollback();
        cx.notify();
    }
}

// ----- IME / text input ------------------------------------------------------------------

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _actual: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.ime_marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.ime_marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked = None;
        self.input_text(text, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked = (!new_text.is_empty()).then(|| new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.layout.map(|l| l.cursor_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

// ----- rendering --------------------------------------------------------------------------

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chrome_bg = shade(self.theme.background, if is_dark(self.theme.background) { 22 } else { -18 });
        let chrome_fg = self.theme.foreground;

        let mut root = div()
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(hsla(self.theme.background))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::scroll_page_up))
            .on_action(cx.listener(Self::scroll_page_down))
            .on_action(cx.listener(Self::scroll_to_top))
            .on_action(cx.listener(Self::scroll_to_bottom))
            .on_action(cx.listener(Self::clear_scrollback))
            .on_action(cx.listener(Self::prev_prompt))
            .on_action(cx.listener(Self::next_prompt))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers))
            .on_mouse_down(GpuiButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(GpuiButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(GpuiButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(TerminalElement::new(cx.entity()));

        let badge = |text: String| {
            div()
                .absolute()
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .bg(hsla(chrome_bg))
                .text_color(hsla(chrome_fg))
                .border_1()
                .border_color(rgba(0xffffff22))
                .child(text)
        };

        if let Some(s) = &self.search {
            let status = &self.search_status;
            let counter = match (&status.error, status.current) {
                (Some(_), _) => "invalid regex".to_string(),
                (None, Some(i)) => format!("{}/{}", i + 1, status.total),
                (None, None) if s.query.is_empty() => String::new(),
                (None, None) => "no results".into(),
            };
            let flags = format!(
                "{}{}",
                if s.case_sensitive { "[Aa] " } else { "[aa] " },
                if s.regex { "[.*]" } else { "[abc]" }
            );
            root = root.child(
                badge(format!("Find: {}▏  {}  {}", s.query, counter, flags)).top_2().right_4(),
            );
        }
        if let Some(code) = self.exited {
            root = root.child(
                badge(format!("Process exited with code {code} — press Enter to close"))
                    .bottom_2()
                    .left_4()
                    .bg(rgb(0x5a1d1d))
                    .text_color(rgb(0xffdede)),
            );
        }
        if let Some(text) = &self.pending_paste {
            let lines = text.lines().count();
            root = root.child(
                badge(format!("Paste {lines} lines? Enter = paste · Esc = cancel")).bottom_2().left_4(),
            );
        }
        root
    }
}

fn is_dark(c: niu_term::Rgb) -> bool {
    (c.r as u32 * 299 + c.g as u32 * 587 + c.b as u32 * 114) / 1000 < 128
}
