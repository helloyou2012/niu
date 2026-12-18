//! A terminal session: PTY (ConPTY on Windows) + emulator + I/O thread.
//!
//! Threading model: alacritty's `EventLoop` thread owns PTY I/O and feeds the emulator under a
//! `FairMutex`. UI threads call the methods here, which take the lock briefly. Output wake-ups
//! are coalesced: the handler receives at most one [`SessionEvent::Wakeup`] between calls to
//! [`Session::snapshot`].
//!
//! Do not drop the last `Arc<Session>` from inside the event handler (it would join the I/O
//! thread from itself); hold a `Weak<Session>` in handlers instead.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::thread::JoinHandle;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexSearch};
use alacritty_terminal::term::{self, Term, TermMode};
use alacritty_terminal::tty::{self, Pty, Shell};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle};

use crate::config::{Config, CursorStyleConfig, Osc52Config};
use crate::images::{ImageStore, Placement, PLACEHOLDER};
use crate::io_loop::{EventLoop, EventLoopSender, Msg, State, PROMPT_MARK};
use crate::stream::{CellInfo, Filter, StreamContext, StreamEvent, DEFAULT_MAX_CAPTURE};
use crate::keys::{encode_key, encode_key_event, encode_modifier_changes, Key, KeyEvent, KeyKind, KeyOptions, Mods, NamedKey};
use crate::mouse::{self, MouseAction, MouseButton};
use crate::shell::ShellSpec;
use crate::snapshot::{build_snapshot, Highlights, RenderOptions, Snapshot};
use crate::theme::Theme;

const MAX_SEARCH_MATCHES: usize = 20_000;

/// Viewport cell coordinates (0-based, row 0 = top visible row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridPos {
    pub col: usize,
    pub row: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    /// Double-click: word.
    Word,
    /// Triple-click: line.
    Line,
}

impl From<SelectionKind> for SelectionType {
    fn from(k: SelectionKind) -> Self {
        match k {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Block => SelectionType::Block,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        }
    }
}

pub type ClipboardFormatter = Arc<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Clone)]
pub enum SessionEvent {
    /// New output is available; call [`Session::snapshot`] and repaint.
    Wakeup,
    Title(String),
    ResetTitle,
    Bell,
    CursorBlinkingChange,
    /// OSC 52 clipboard write requested by the program.
    ClipboardStore(String),
    /// OSC 52 clipboard read requested; feed the clipboard text through `formatter` and
    /// send the result with [`Session::write_bytes`].
    ClipboardLoad(ClipboardFormatter),
    ChildExit(i32),
    /// The I/O loop is shutting down.
    Exit,
    /// Working directory reported by the shell (OSC 7 / OSC 9;9).
    Cwd(String),
    /// OSC 133;D — a command finished (exit code if the shell reports it).
    CommandFinished(Option<i32>),
    /// OSC 133;A — a new prompt is being drawn.
    PromptStart,
}

pub type EventHandler = Arc<dyn Fn(SessionEvent) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub shell: ShellSpec,
    pub working_directory: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
    pub scrollback: usize,
    pub cursor_style: CursorStyleConfig,
    pub cursor_blink: bool,
    pub osc52: Osc52Config,
    pub alt_sends_escape: bool,
    pub bold_is_bright: bool,
    pub kitty_keyboard: bool,
    pub min_contrast: f32,
    /// Decode inline images (sixel, iTerm2, kitty graphics).
    pub images: bool,
}

impl SessionOptions {
    pub fn from_config(cfg: &Config, shell: ShellSpec, cols: u16, rows: u16, cell_width: u16, cell_height: u16) -> Self {
        let mut env = BTreeMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "niu-terminal".into());
        env.insert("TERM_PROGRAM_VERSION".into(), env!("CARGO_PKG_VERSION").into());
        env.extend(cfg.shell.env.clone());
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        Self {
            shell,
            working_directory: cfg.shell.working_directory.clone().or(home),
            env,
            cols,
            rows,
            cell_width,
            cell_height,
            scrollback: cfg.terminal.scrollback,
            cursor_style: cfg.terminal.cursor_style,
            cursor_blink: cfg.terminal.cursor_blink,
            osc52: cfg.terminal.osc52,
            alt_sends_escape: cfg.terminal.alt_sends_escape,
            bold_is_bright: cfg.terminal.bold_is_bright,
            kitty_keyboard: cfg.terminal.kitty_keyboard,
            min_contrast: cfg.terminal.minimum_contrast,
            images: cfg.terminal.images,
        }
    }
}

/// `Dimensions` for creating/resizing a `Term`.
#[derive(Debug, Clone, Copy)]
pub struct TermSize {
    pub columns: usize,
    pub screen_lines: usize,
}

impl TermSize {
    pub fn new(columns: usize, screen_lines: usize) -> Self {
        Self { columns, screen_lines }
    }
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }
    fn screen_lines(&self) -> usize {
        self.screen_lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    sender: OnceLock<EventLoopSender>,
    handler: RwLock<EventHandler>,
    dirty: AtomicBool,
    window_size: Mutex<WindowSize>,
    theme: RwLock<Theme>,
    cwd: Mutex<Option<String>>,
}

impl Inner {
    fn emit(&self, event: SessionEvent) {
        let handler = self.handler.read().unwrap_or_else(|e| e.into_inner()).clone();
        handler(event);
    }

    fn write(&self, bytes: Vec<u8>) {
        if let Some(s) = self.sender.get() {
            let _ = s.send(Msg::Input(Cow::Owned(bytes)));
        }
    }
}

#[derive(Clone)]
pub struct Listener(Arc<Inner>);

impl EventListener for Listener {
    // NOTE: called from the I/O thread while the terminal lock is held. Never lock the
    // terminal in here.
    fn send_event(&self, event: Event) {
        let i = &self.0;
        match event {
            Event::Wakeup => {
                if !i.dirty.swap(true, Ordering::AcqRel) {
                    i.emit(SessionEvent::Wakeup);
                }
            }
            Event::PtyWrite(s) => i.write(s.into_bytes()),
            Event::ColorRequest(idx, fmt) => {
                let color = i.theme.read().unwrap_or_else(|e| e.into_inner()).color_for_index(idx);
                i.write(fmt(color).into_bytes());
            }
            Event::TextAreaSizeRequest(fmt) => {
                let size = *lock(&i.window_size);
                i.write(fmt(size).into_bytes());
            }
            Event::Title(t) => i.emit(SessionEvent::Title(t)),
            Event::ResetTitle => i.emit(SessionEvent::ResetTitle),
            Event::Bell => i.emit(SessionEvent::Bell),
            Event::CursorBlinkingChange => i.emit(SessionEvent::CursorBlinkingChange),
            Event::ClipboardStore(_, text) => i.emit(SessionEvent::ClipboardStore(text)),
            Event::ClipboardLoad(_, f) => i.emit(SessionEvent::ClipboardLoad(f)),
            Event::ChildExit(code) => i.emit(SessionEvent::ChildExit(code)),
            Event::Exit => i.emit(SessionEvent::Exit),
            Event::MouseCursorDirty => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchStatus {
    pub total: usize,
    /// 0-based index of the current match.
    pub current: Option<usize>,
    /// Regex compile error, if any.
    pub error: Option<String>,
}

struct SearchState {
    pattern: String,
    matches: Vec<Match>,
    current: usize,
}

pub struct Session {
    term: Arc<FairMutex<Term<Listener>>>,
    inner: Arc<Inner>,
    sender: EventLoopSender,
    thread: Mutex<Option<JoinHandle<(EventLoop<Pty, Listener>, State)>>>,
    dims: Mutex<(u16, u16, u16, u16)>,
    search: Mutex<Option<SearchState>>,
    images: Arc<ImageStore>,
    child_pid: Option<u32>,
    last_gc: Mutex<std::time::Instant>,
    alt_escape: AtomicBool,
    bold_is_bright: AtomicBool,
    min_contrast: AtomicU32,
}

fn clamp_dims(cols: u16, rows: u16) -> (u16, u16) {
    (cols.max(2), rows.max(1))
}

impl Session {
    pub fn spawn(opts: SessionOptions, theme: Theme, handler: EventHandler) -> io::Result<Arc<Session>> {
        let (cols, rows) = clamp_dims(opts.cols, opts.rows);
        let window_size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: opts.cell_width.max(1),
            cell_height: opts.cell_height.max(1),
        };

        let mut pty_opts = tty::Options {
            shell: Some(Shell::new(opts.shell.program.clone(), opts.shell.args.clone())),
            working_directory: opts.working_directory.clone(),
            drain_on_exit: true,
            env: opts.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            ..Default::default()
        };
        #[cfg(windows)]
        {
            pty_opts.escape_args = true;
        }
        #[cfg(not(windows))]
        {
            let _ = &mut pty_opts;
        }
        let pty = tty::new(&pty_opts, window_size, 0)?;
        #[cfg(unix)]
        let child_pid = Some(pty.child().id());
        #[cfg(not(unix))]
        let child_pid: Option<u32> = None;

        let inner = Arc::new(Inner {
            sender: OnceLock::new(),
            handler: RwLock::new(handler),
            dirty: AtomicBool::new(false),
            window_size: Mutex::new(window_size),
            theme: RwLock::new(theme),
            cwd: Mutex::new(opts.working_directory.as_ref().map(|p| p.to_string_lossy().into_owned())),
        });
        let listener = Listener(inner.clone());

        let shape = match opts.cursor_style {
            CursorStyleConfig::Block => CursorShape::Block,
            CursorStyleConfig::Underline => CursorShape::Underline,
            CursorStyleConfig::Beam => CursorShape::Beam,
        };
        let term_cfg = term::Config {
            scrolling_history: opts.scrollback.min(100_000),
            default_cursor_style: CursorStyle { shape, blinking: opts.cursor_blink },
            osc52: match opts.osc52 {
                Osc52Config::Disabled => term::Osc52::Disabled,
                Osc52Config::CopyOnly => term::Osc52::OnlyCopy,
                Osc52Config::PasteOnly => term::Osc52::OnlyPaste,
                Osc52Config::CopyPaste => term::Osc52::CopyPaste,
            },
            kitty_keyboard: opts.kitty_keyboard,
            ..Default::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(
            term_cfg,
            &TermSize::new(cols as usize, rows as usize),
            listener.clone(),
        )));

        let images = ImageStore::new();
        let ctx = StreamContext {
            store: images.clone(),
            cell_info: {
                let i = inner.clone();
                Arc::new(move || {
                    let ws = *lock(&i.window_size);
                    CellInfo {
                        cell_w: ws.cell_width as u32,
                        cell_h: ws.cell_height as u32,
                        cols: ws.num_cols as u32,
                        rows: ws.num_lines as u32,
                    }
                })
            },
            on_event: {
                let i = inner.clone();
                Arc::new(move |e| match e {
                    StreamEvent::Cwd(p) => {
                        *lock(&i.cwd) = Some(p.clone());
                        i.emit(SessionEvent::Cwd(p));
                    }
                    StreamEvent::CommandFinished(c) => i.emit(SessionEvent::CommandFinished(c)),
                    StreamEvent::PromptStart => i.emit(SessionEvent::PromptStart),
                })
            },
            reply: {
                let i = inner.clone();
                Arc::new(move |b| i.write(b))
            },
            images: opts.images,
            max_capture: DEFAULT_MAX_CAPTURE,
        };
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, Box::new(Filter::new(ctx)))?;
        let sender = event_loop.channel();
        let _ = inner.sender.set(sender.clone());
        let handle = event_loop.spawn();

        Ok(Arc::new(Session {
            term,
            inner,
            sender,
            thread: Mutex::new(Some(handle)),
            dims: Mutex::new((cols, rows, opts.cell_width.max(1), opts.cell_height.max(1))),
            search: Mutex::new(None),
            images,
            child_pid,
            last_gc: Mutex::new(std::time::Instant::now()),
            alt_escape: AtomicBool::new(opts.alt_sends_escape),
            bold_is_bright: AtomicBool::new(opts.bold_is_bright),
            min_contrast: AtomicU32::new(opts.min_contrast.to_bits()),
        }))
    }

    // ----- state ------------------------------------------------------------------------

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn size(&self) -> (u16, u16) {
        let d = lock(&self.dims);
        (d.0, d.1)
    }

    /// Frees bitmaps whose placeholder cells have all scrolled out of history or been erased.
    /// Runs at most every few seconds from [`Session::snapshot`]; returns how many were freed.
    pub fn gc_images(&self) -> usize {
        let term = self.term.lock();
        self.gc_locked(&term)
    }

    fn maybe_gc_images(&self, term: &Term<Listener>) {
        if self.images.is_empty() {
            return;
        }
        let mut last = lock(&self.last_gc);
        if last.elapsed() < std::time::Duration::from_secs(5) {
            return;
        }
        *last = std::time::Instant::now();
        drop(last);
        self.gc_locked(term);
    }

    fn gc_locked(&self, term: &Term<Listener>) -> usize {
        use alacritty_terminal::vte::ansi::Color;
        let mut used = std::collections::HashSet::new();
        let grid = term.grid();
        for l in term.topmost_line().0..=term.bottommost_line().0 {
            let row = &grid[Line(l)];
            for c in 0..term.columns() {
                let cell = &row[Column(c)];
                if cell.c == PLACEHOLDER {
                    if let Color::Spec(f) = cell.fg {
                        used.insert(crate::images::rgb_to_id(f.r, f.g, f.b));
                    }
                }
            }
        }
        self.images.retain_placements(&used)
    }

    /// Grid line numbers (negative = scrollback) of rows the shell marked as prompts with
    /// `OSC 133;A`, in ascending order.
    pub fn prompt_lines(&self) -> Vec<i32> {
        use alacritty_terminal::vte::ansi::Color;
        let term = self.term.lock();
        let grid = term.grid();
        let last = Column(term.columns().saturating_sub(1));
        let (r, g, b) = PROMPT_MARK;
        (term.topmost_line().0..=term.bottommost_line().0)
            .filter(|l| {
                matches!(grid[Line(*l)][last].underline_color(),
                    Some(Color::Spec(c)) if (c.r, c.g, c.b) == (r, g, b))
            })
            .collect()
    }

    /// Scrolls so the previous/next shell prompt is at the top of the viewport.
    /// Returns `false` when there is nowhere to go (the view then stays put, or snaps to the
    /// bottom when looking for a later prompt).
    pub fn jump_prompt(&self, previous: bool) -> bool {
        let marks = self.prompt_lines();
        let mut term = self.term.lock();
        let offset = term.grid().display_offset() as i32;
        let top = -offset;
        let target = if previous {
            marks.iter().copied().filter(|l| *l < top).max()
        } else {
            // only prompts that actually move the view towards the bottom
            marks.iter().copied().filter(|l| *l > top && (-*l).max(0) < offset).min()
        };
        match target {
            Some(line) => {
                let new_offset = (-line).max(0);
                term.scroll_display(Scroll::Delta(new_offset - offset));
                drop(term);
                self.inner.emit(SessionEvent::Wakeup);
                true
            }
            None => {
                if !previous && offset > 0 {
                    term.scroll_display(Scroll::Bottom);
                    drop(term);
                    self.inner.emit(SessionEvent::Wakeup);
                }
                false
            }
        }
    }

    /// Looks up an inline image placement referenced by a [`crate::snapshot::ImageTile`].
    pub fn image(&self, id: u32) -> Option<Arc<Placement>> {
        self.images.get(id)
    }

    /// Current working directory of the shell: the last OSC 7 / 9;9 report, else (on Linux)
    /// the child's `/proc/<pid>/cwd`, else the directory it was started in.
    pub fn cwd(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.child_pid {
            if let Ok(p) = std::fs::read_link(format!("/proc/{pid}/cwd")) {
                return Some(p.to_string_lossy().into_owned());
            }
        }
        let _ = self.child_pid;
        lock(&self.inner.cwd).clone()
    }

    /// Redirects session events (used when a tab moves to another window).
    pub fn set_handler(&self, handler: EventHandler) {
        *self.inner.handler.write().unwrap_or_else(|e| e.into_inner()) = handler;
        self.inner.emit(SessionEvent::Wakeup);
    }

    /// Reports modifier-key presses/releases to programs that use the kitty protocol.
    pub fn modifiers_changed(&self, prev: Mods, now: Mods) {
        let bytes = encode_modifier_changes(prev, now, self.mode());
        if !bytes.is_empty() {
            self.write_bytes(bytes);
        }
    }

    pub fn set_theme(&self, theme: Theme) {
        *self.inner.theme.write().unwrap_or_else(|e| e.into_inner()) = theme;
    }

    pub fn set_alt_sends_escape(&self, on: bool) {
        self.alt_escape.store(on, Ordering::Relaxed);
    }

    pub fn set_min_contrast(&self, ratio: f32) {
        self.min_contrast.store(ratio.to_bits(), Ordering::Relaxed);
    }

    pub fn set_bold_is_bright(&self, on: bool) {
        self.bold_is_bright.store(on, Ordering::Relaxed);
    }

    /// Builds the render snapshot and re-arms wake-up notifications.
    pub fn snapshot(&self, theme: &Theme) -> Snapshot {
        self.inner.dirty.store(false, Ordering::Release);
        let search = lock(&self.search);
        let (matches, current): (&[Match], Option<usize>) = match search.as_ref() {
            Some(s) => (&s.matches, Some(s.current)),
            None => (&[], None),
        };
        let term = self.term.lock();
        self.maybe_gc_images(&term);
        build_snapshot(
            &term,
            theme,
            RenderOptions {
                bold_is_bright: self.bold_is_bright.load(Ordering::Relaxed),
                min_contrast: f32::from_bits(self.min_contrast.load(Ordering::Relaxed)),
            },
            Highlights { matches, current },
        )
    }

    // ----- input ------------------------------------------------------------------------

    pub fn write_bytes(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.sender.send(Msg::Input(bytes.into()));
    }

    fn snap_to_bottom_and_deselect(&self) {
        let mut t = self.term.lock();
        t.selection = None;
        if t.grid().display_offset() > 0 {
            t.scroll_display(Scroll::Bottom);
        }
    }

    /// Sends typed text (already IME-composed) to the program.
    pub fn send_text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.snap_to_bottom_and_deselect();
        self.write_bytes(text.as_bytes().to_vec());
    }

    /// Encodes and sends a key chord. Returns `false` if the key has no terminal encoding
    /// (the caller should then fall back to sending typed text).
    pub fn send_key(&self, key: Key, mods: Mods) -> bool {
        let opts = KeyOptions { alt_sends_escape: self.alt_escape.load(Ordering::Relaxed) };
        match encode_key(key, mods, self.mode(), opts) {
            Some(bytes) => {
                self.snap_to_bottom_and_deselect();
                self.write_bytes(bytes);
                true
            }
            None => false,
        }
    }

    /// Sends a full key event (press/repeat/release), honoring the kitty keyboard protocol.
    /// Returns `true` if bytes were produced (the caller should then swallow the event).
    pub fn send_key_event(&self, ev: &KeyEvent) -> bool {
        let opts = KeyOptions { alt_sends_escape: self.alt_escape.load(Ordering::Relaxed) };
        match encode_key_event(ev, self.mode(), opts) {
            Some(bytes) => {
                if ev.kind != KeyKind::Release {
                    self.snap_to_bottom_and_deselect();
                }
                self.write_bytes(bytes);
                true
            }
            None => false,
        }
    }

    /// Whether key-release events matter to the program (kitty "report event types").
    pub fn wants_key_release(&self) -> bool {
        self.mode().contains(TermMode::REPORT_EVENT_TYPES)
    }

    pub fn paste(&self, text: &str) {
        let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
        let bytes = paste_bytes(text, bracketed);
        if bytes.is_empty() {
            return;
        }
        self.snap_to_bottom_and_deselect();
        self.write_bytes(bytes);
    }

    /// Multi-line paste into a program that did not enable bracketed paste is dangerous
    /// (each newline executes). UIs should confirm in that case.
    pub fn paste_needs_confirmation(&self, text: &str) -> bool {
        text.contains(['\n', '\r']) && !self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn focus_changed(&self, focused: bool) {
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write_bytes(if focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
        }
    }

    /// Sends a mouse report if the program enabled mouse tracking (and Shift is not held,
    /// which by convention bypasses tracking to allow selection). Returns `true` if consumed.
    pub fn mouse_report(&self, button: MouseButton, action: MouseAction, pos: GridPos, mods: Mods) -> bool {
        let mode = self.mode();
        if mods.shift || !mouse::reporting_enabled(mode) {
            return false;
        }
        if let Some(bytes) = mouse::encode_mouse(mode, button, action, pos.col, pos.row, mods) {
            self.write_bytes(bytes);
        }
        true
    }

    /// Wheel handling. `lines > 0` scrolls towards older content (wheel up).
    pub fn wheel(&self, lines: i32, pos: GridPos, mods: Mods) {
        if lines == 0 {
            return;
        }
        let mode = self.mode();
        let n = lines.unsigned_abs() as usize;
        if !mods.shift && mouse::reporting_enabled(mode) {
            let button = if lines > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
            if let Some(seq) = mouse::encode_mouse(mode, button, MouseAction::Press, pos.col, pos.row, mods) {
                let mut all = Vec::with_capacity(seq.len() * n);
                for _ in 0..n {
                    all.extend_from_slice(&seq);
                }
                self.write_bytes(all);
            }
        } else if !mods.shift && mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let named = if lines > 0 { NamedKey::Up } else { NamedKey::Down };
            if let Some(seq) = encode_key(Key::Named(named), Mods::NONE, mode, KeyOptions::default()) {
                let mut all = Vec::with_capacity(seq.len() * n);
                for _ in 0..n {
                    all.extend_from_slice(&seq);
                }
                self.write_bytes(all);
            }
        } else {
            self.scroll(Scroll::Delta(lines));
        }
    }

    // ----- scrolling --------------------------------------------------------------------

    pub fn scroll(&self, s: Scroll) {
        self.term.lock().scroll_display(s);
        self.inner.dirty.store(false, Ordering::Release);
        self.inner.emit(SessionEvent::Wakeup);
    }

    /// Scrolls the viewport by whole lines (positive = towards older output).
    pub fn scroll_lines(&self, lines: i32) {
        self.scroll(Scroll::Delta(lines));
    }

    pub fn scroll_page_up(&self) {
        self.scroll(Scroll::PageUp);
    }
    pub fn scroll_page_down(&self) {
        self.scroll(Scroll::PageDown);
    }
    pub fn scroll_to_top(&self) {
        self.scroll(Scroll::Top);
    }
    pub fn scroll_to_bottom(&self) {
        self.scroll(Scroll::Bottom);
    }

    pub fn clear_scrollback(&self) {
        self.term.lock().grid_mut().clear_history();
        self.inner.emit(SessionEvent::Wakeup);
    }

    // ----- resize -----------------------------------------------------------------------

    /// Resizes grid and PTY. No-op if nothing changed.
    pub fn resize(&self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        let (cols, rows) = clamp_dims(cols, rows);
        let (cw, ch) = (cell_width.max(1), cell_height.max(1));
        {
            let mut d = lock(&self.dims);
            if *d == (cols, rows, cw, ch) {
                return;
            }
            *d = (cols, rows, cw, ch);
        }
        let ws = WindowSize { num_lines: rows, num_cols: cols, cell_width: cw, cell_height: ch };
        *lock(&self.inner.window_size) = ws;
        let _ = self.sender.send(Msg::Resize(ws));
        self.term.lock().resize(TermSize::new(cols as usize, rows as usize));
    }

    // ----- selection --------------------------------------------------------------------

    fn viewport_point(t: &Term<Listener>, pos: GridPos) -> Point {
        let rows = t.screen_lines();
        let cols = t.columns();
        let row = pos.row.min(rows.saturating_sub(1)) as i32;
        let col = pos.col.min(cols.saturating_sub(1));
        Point::new(Line(row - t.grid().display_offset() as i32), Column(col))
    }

    pub fn selection_start(&self, kind: SelectionKind, pos: GridPos, right_half: bool) {
        let mut t = self.term.lock();
        let p = Self::viewport_point(&t, pos);
        let side = if right_half { Side::Right } else { Side::Left };
        t.selection = Some(Selection::new(kind.into(), p, side));
    }

    pub fn selection_update(&self, pos: GridPos, right_half: bool) {
        let mut t = self.term.lock();
        let p = Self::viewport_point(&t, pos);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(sel) = t.selection.as_mut() {
            sel.update(p, side);
        }
    }

    pub fn selection_clear(&self) {
        self.term.lock().selection = None;
    }

    pub fn has_selection(&self) -> bool {
        self.term.lock().selection.as_ref().map_or(false, |s| !s.is_empty())
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .map(|s| s.replace(PLACEHOLDER, " "))
            .filter(|s| !s.trim().is_empty())
    }

    pub fn select_all(&self) {
        let mut t = self.term.lock();
        let start = Point::new(t.topmost_line(), Column(0));
        let end = Point::new(t.bottommost_line(), t.last_column());
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        t.selection = Some(sel);
    }

    // ----- links ------------------------------------------------------------------------

    /// URL under the cursor: an OSC 8 hyperlink if present, otherwise a detected http(s)/file
    /// URL in the visible row. Callers must still check [`crate::url::is_safe_url`].
    pub fn url_at(&self, pos: GridPos) -> Option<String> {
        let t = self.term.lock();
        let p = Self::viewport_point(&t, pos);
        if let Some(link) = t.grid()[p].hyperlink() {
            return Some(link.uri().to_string());
        }
        let row: Vec<char> = (0..t.columns())
            .map(|c| {
                let cell = &t.grid()[Point::new(p.line, Column(c))];
                if cell.flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    '\0'
                } else {
                    cell.c
                }
            })
            .collect();
        crate::url::url_at(&row, p.column.0)
    }

    // ----- search -----------------------------------------------------------------------

    /// Starts or updates a search. Empty query clears it.
    pub fn search_set(&self, query: &str, case_sensitive: bool, regex: bool) -> SearchStatus {
        if query.is_empty() {
            self.search_clear();
            return SearchStatus::default();
        }
        let mut pattern = if regex { query.to_string() } else { regex_escape(query) };
        // alacritty applies "smart case" (insensitive iff the pattern has no uppercase letter);
        // always state the flag explicitly so the UI toggle is authoritative.
        pattern.insert_str(0, if case_sensitive { "(?-i)" } else { "(?i)" });
        let mut re = match RegexSearch::new(&pattern) {
            Ok(r) => r,
            Err(e) => {
                *lock(&self.search) = None;
                return SearchStatus { total: 0, current: None, error: Some(e.to_string()) };
            }
        };
        let mut term = self.term.lock();
        let matches = find_matches(&term, &mut re);
        let top = Line(-(term.grid().display_offset() as i32));
        let current = matches.iter().position(|m| m.start().line >= top).unwrap_or(0);
        if let Some(m) = matches.get(current) {
            term.scroll_to_point(*m.start());
        }
        let status = SearchStatus {
            total: matches.len(),
            current: (!matches.is_empty()).then_some(current),
            error: None,
        };
        *lock(&self.search) = Some(SearchState { pattern, matches, current });
        drop(term);
        self.inner.emit(SessionEvent::Wakeup);
        status
    }

    /// Moves to the next/previous match (wrapping).
    pub fn search_step(&self, forward: bool) -> SearchStatus {
        let mut guard = lock(&self.search);
        let Some(st) = guard.as_mut() else { return SearchStatus::default() };
        if st.matches.is_empty() {
            return SearchStatus::default();
        }
        let n = st.matches.len();
        st.current = if forward { (st.current + 1) % n } else { (st.current + n - 1) % n };
        let start = *st.matches[st.current].start();
        let status = SearchStatus { total: n, current: Some(st.current), error: None };
        drop(guard);
        self.term.lock().scroll_to_point(start);
        self.inner.emit(SessionEvent::Wakeup);
        status
    }

    /// Re-runs the active search against new output (UIs should throttle this).
    pub fn search_refresh(&self) -> SearchStatus {
        let mut guard = lock(&self.search);
        let Some(st) = guard.as_mut() else { return SearchStatus::default() };
        let Ok(mut re) = RegexSearch::new(&st.pattern) else { return SearchStatus::default() };
        let prev = st.matches.get(st.current).map(|m| *m.start());
        let term = self.term.lock();
        st.matches = find_matches(&term, &mut re);
        st.current = match prev {
            Some(p) => st.matches.iter().position(|m| *m.start() >= p).unwrap_or(0),
            None => 0,
        };
        SearchStatus {
            total: st.matches.len(),
            current: (!st.matches.is_empty()).then_some(st.current),
            error: None,
        }
    }

    pub fn search_clear(&self) {
        *lock(&self.search) = None;
        self.inner.emit(SessionEvent::Wakeup);
    }

    pub fn search_active(&self) -> bool {
        lock(&self.search).is_some()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
        let handle = lock(&self.thread).take();
        if let Some(h) = handle {
            if h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
    }
}

fn find_matches<T>(term: &Term<T>, re: &mut RegexSearch) -> Vec<Match> {
    let mut out: Vec<Match> = Vec::new();
    let mut origin = Point::new(term.topmost_line(), Column(0));
    while out.len() < MAX_SEARCH_MATCHES {
        let Some(m) = term.search_next(re, origin, Direction::Right, Side::Left, None) else { break };
        if let Some(last) = out.last() {
            if m.start() <= last.start() {
                break; // wrapped around
            }
        }
        origin = m.end().add(term, Boundary::None, 1);
        out.push(m);
    }
    out
}

/// Escapes regex metacharacters for literal search.
pub fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Bytes to send for a paste. Bracketed: strips ESC so the text cannot close the bracket early.
/// Plain: newlines become carriage returns, like typing Enter.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    if bracketed {
        let clean: String = text.chars().filter(|&c| c != '\x1b').collect();
        let mut v = b"\x1b[200~".to_vec();
        v.extend_from_slice(clean.as_bytes());
        v.extend_from_slice(b"\x1b[201~");
        v
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_encoding() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(paste_bytes("a\r\nb", false), b"a\rb");
        assert_eq!(paste_bytes("hi", true), b"\x1b[200~hi\x1b[201~");
        // an attacker-controlled clipboard cannot end the bracket early
        assert_eq!(paste_bytes("x\x1b[201~rm -rf /", true), b"\x1b[200~x[201~rm -rf /\x1b[201~");
        assert!(paste_bytes("", true).is_empty());
    }

    #[test]
    fn literal_escape() {
        assert_eq!(regex_escape("a.b*(c)"), "a\\.b\\*\\(c\\)");
    }
}
