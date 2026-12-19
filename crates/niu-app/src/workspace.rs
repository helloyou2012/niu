//! Window content: draggable tab bar, split-pane trees, notice banner.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, relative, rgb, rgba, transparent_black, AnyElement, App, Bounds, Context,
    CursorStyle, Entity, EntityId, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowOptions,
};
use niu_term::config::LoadedConfig;
use niu_term::panes::{pick_neighbor, ratio_from_drag, Axis as SplitAxis, Dir, Node as PNode, Rect};
use niu_term::shell::{resolve_shell_with_embedded, ResolvedShell, ShellSource};
use niu_term::{Config, Session, Theme};

use crate::actions::*;
use crate::convert::{hsla, shade};
use crate::keymap;
use crate::terminal_view::{start, Started, TerminalEvent, TerminalView};

const DIVIDER: f32 = 4.0;

type Node = PNode<EntityId, Entity<TerminalView>>;

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect::new(f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height))
}

fn pane_rect(v: &Entity<TerminalView>, cx: &App) -> Option<Rect> {
    v.read(cx).pane_bounds().map(rect)
}

struct Tab {
    root: Option<Node>,
    active: EntityId,
    subs: HashMap<EntityId, Subscription>,
    /// A maximised pane hides its siblings until toggled back.
    zoomed: Option<EntityId>,
}

impl Tab {
    fn root(&self) -> &Node {
        self.root.as_ref().expect("tab always has a root while alive")
    }
    fn leaves(&self) -> Vec<Entity<TerminalView>> {
        self.root().leaves().into_iter().map(|(_, l)| l.clone()).collect()
    }
}

#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
}

struct DragPreview {
    title: SharedString,
    position: Point<Pixels>,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().pl(self.position.x - px(40.)).pt(self.position.y - px(12.)).child(
            div()
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .bg(rgba(0x3b3b3bee))
                .text_color(rgb(0xffffff))
                .shadow_md()
                .child(self.title.clone()),
        )
    }
}

/// A tab (with its running sessions) travelling to another window.
pub struct Detached {
    root: PNode<(), (Arc<Session>, SharedString)>,
    active_index: usize,
}

/// Opens a new top-level window containing a [`Workspace`].
pub fn open_window(cx: &mut App, loaded: LoadedConfig, notices: Vec<String>, detached: Option<Detached>) {
    let bounds = Bounds::centered(
        None,
        gpui::size(px(loaded.config.window.width), px(loaded.config.window.height)),
        cx,
    );
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("niu terminal".into()), ..Default::default() }),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| Workspace::new(loaded, notices, detached, window, cx)),
    )
    .detach_and_log_err(cx);
}

pub struct Workspace {
    tabs: Vec<Tab>,
    active: usize,
    config: Config,
    theme: Theme,
    shell: ResolvedShell,
    /// Extra environment for the built-in shell (see `embedded::embedded_shell`).
    shell_env: Vec<(String, String)>,
    font_family: String,
    notices: Vec<String>,
    focus_handle: FocusHandle,
    divider_drag: Option<Vec<bool>>,
    /// Pane being moved with Ctrl+Shift+drag, and the pane currently under the pointer.
    pane_drag: Option<EntityId>,
    pane_drop: Option<EntityId>,
    /// Tab (or the `+` button, `usize::MAX`) under the pointer while dragging a pane.
    pane_drop_tab: Option<usize>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Picks a verified monospace family: installed, and 'i' as wide as 'W'.
fn resolve_font(config: &Config, window: &Window, notices: &mut Vec<String>) -> String {
    let ts = window.text_system().clone();
    let installed = ts.all_font_names();
    let size = px(config.font.size);
    let probe = |family: &str| {
        let font_id = ts.resolve_font(&gpui::font(family.to_string()));
        match (ts.advance(font_id, size, 'i'), ts.advance(font_id, size, 'W')) {
            (Ok(a), Ok(b)) => (f32::from(a.width) - f32::from(b.width)).abs() < 0.5,
            _ => false,
        }
    };
    let choice = niu_term::fonts::choose(&config.font.family, &installed, &probe);
    notices.extend(choice.warning);
    choice.family
}

fn build_theme(config: &Config, notices: &mut Vec<String>) -> Theme {
    let (theme, warnings) = Theme::from_config(&config.theme);
    notices.extend(warnings);
    theme
}

impl Workspace {
    pub fn new(
        loaded: LoadedConfig,
        mut notices: Vec<String>,
        detached: Option<Detached>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(e) = &loaded.error {
            notices.push(format!("Config error (using defaults): {e}"));
        }
        notices.extend(loaded.warnings.iter().cloned());
        let theme = build_theme(&loaded.config, &mut notices);
        let embedded = crate::embedded::embedded_shell();
        let (embedded_spec, shell_env) = match embedded {
            Some(e) => (Some(e.spec), e.env),
            None => (None, Vec::new()),
        };
        let shell = resolve_shell_with_embedded(&loaded.config.shell, embedded_spec);
        if shell.source == ShellSource::SystemFallback {
            notices.push(format!(
                "niu was not found (set shell.program, NIU_SHELL, or put niu on PATH); using {}",
                shell.spec.program
            ));
        }
        let font_family = resolve_font(&loaded.config, window, &mut notices);
        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            config: loaded.config,
            theme,
            shell,
            shell_env,
            font_family,
            notices,
            focus_handle: cx.focus_handle(),
            divider_drag: None,
            pane_drag: None,
            pane_drop: None,
            pane_drop_tab: None,
        };
        match detached {
            Some(d) => this.adopt_tab(d, window, cx),
            None => this.add_tab(window, cx),
        }
        this
    }

    // ----- panes & tabs ---------------------------------------------------------------------

    /// Wires a view to the workspace: title/focus/close notifications.
    fn create_view(&self, started: Started, window: &mut Window, cx: &mut Context<Self>) -> (Entity<TerminalView>, Subscription) {
        let (config, theme, family) = (self.config.clone(), self.theme.clone(), self.font_family.clone());
        let view = cx.new(|cx| TerminalView::new(started, &config, theme, family, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, view, event: &TerminalEvent, window, cx| match event {
            TerminalEvent::TitleChanged => {
                this.sync_window_title(window, cx);
                cx.notify();
            }
            TerminalEvent::Focused => this.pane_focused(view.entity_id(), window, cx),
            TerminalEvent::PaneDragStart => {
                this.pane_drag = Some(view.entity_id());
                this.pane_drop = None;
                cx.notify();
            }
            TerminalEvent::Close => this.close_pane_by_id(view.entity_id(), window, cx),
        });
        (view, sub)
    }

    fn spawn_pane(&mut self, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Option<(Entity<TerminalView>, Subscription)> {
        let mut config = self.config.clone();
        for (k, v) in &self.shell_env {
            config.shell.env.entry(k.clone()).or_insert_with(|| v.clone());
        }
        match start(&config, &self.theme, &self.shell.spec, cwd) {
            Ok(started) => Some(self.create_view(started, window, cx)),
            Err(e) => {
                self.notices.push(format!("Failed to start `{}`: {e}", self.shell.spec.program));
                cx.notify();
                None
            }
        }
    }

    fn active_cwd(&self, cx: &App) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active)?;
        let view = tab.leaves().into_iter().find(|v| v.entity_id() == tab.active)?;
        view.read(cx).session().cwd().map(PathBuf::from)
    }

    /// Builds a tab around sessions that are already running (moved from another window).
    fn adopt_tab(&mut self, d: Detached, window: &mut Window, cx: &mut Context<Self>) {
        let mut subs = HashMap::new();
        let root = d.root.map_leaves(&mut |_, (session, title): (Arc<Session>, SharedString)| {
            let (view, sub) = self.create_view(Started::adopt(session, title.clone()), window, cx);
            let id = view.entity_id();
            subs.insert(id, sub);
            (id, view)
        });
        let active = root.leaves().get(d.active_index).map(|(k, _)| *k).unwrap_or_else(|| root.leaves()[0].0);
        self.tabs.push(Tab { root: Some(root), active, subs, zoomed: None });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn add_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = if self.config.terminal.inherit_cwd_for_tabs { self.active_cwd(cx) } else { None };
        let Some((view, sub)) = self.spawn_pane(cwd, window, cx) else { return };
        let id = view.entity_id();
        let mut subs = HashMap::new();
        subs.insert(id, sub);
        self.tabs.push(Tab { root: Some(Node::leaf(id, view)), active: id, subs, zoomed: None });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = ix;
        let id = self.tabs[ix].active;
        self.focus_pane(id, window, cx);
        self.sync_window_title(window, cx);
        cx.notify();
    }

    fn focus_pane(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            if let Some(v) = tab.leaves().into_iter().find(|v| v.entity_id() == id) {
                let handle = v.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        }
    }

    fn pane_focused(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.root().contains(id)) {
            tab.active = id;
        }
        self.sync_window_title(window, cx);
        cx.notify();
    }

    fn pane_title(&self, tab: &Tab, cx: &App) -> SharedString {
        tab.leaves()
            .into_iter()
            .find(|v| v.entity_id() == tab.active)
            .map(|v| v.read(cx).title())
            .unwrap_or_else(|| "terminal".into())
    }

    /// Tab text: pane title plus `[Z]` when maximised and `✗` after a failed command.
    fn tab_label(&self, tab: &Tab, cx: &App) -> SharedString {
        let mut label = String::new();
        if tab.zoomed.is_some() {
            label.push_str("[Z] ");
        }
        if let Some(v) = tab.leaves().into_iter().find(|v| v.entity_id() == tab.active) {
            if v.read(cx).last_exit().is_some_and(|c| c != 0) {
                label.push_str("✗ ");
            }
        }
        label.push_str(&self.pane_title(tab, cx));
        label.into()
    }

    fn sync_window_title(&self, window: &mut Window, cx: &App) {
        if let Some(tab) = self.tabs.get(self.active) {
            window.set_window_title(&format!("{} — niu terminal", self.pane_title(tab, cx)));
        }
    }

    fn split(&mut self, axis: SplitAxis, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tabs.get(self.active).map(|t| t.active) else { return };
        self.tabs[self.active].zoomed = None;
        let cwd = self.active_cwd(cx);
        let Some((view, sub)) = self.spawn_pane(cwd, window, cx) else { return };
        let new_id = view.entity_id();
        let tab = &mut self.tabs[self.active];
        if let Some(root) = tab.root.as_mut() {
            if root.split_leaf(active_id, axis, new_id, view) {
                tab.subs.insert(new_id, sub);
                tab.active = new_id;
            }
        }
        self.focus_pane(new_id, window, cx);
        cx.notify();
    }

    fn close_pane_by_id(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tix) = self.tabs.iter().position(|t| t.root().contains(id)) else { return };
        let tab = &mut self.tabs[tix];
        let root = tab.root.take().expect("root");
        match root.remove(id) {
            Some(rest) => {
                tab.subs.remove(&id);
                if tab.zoomed == Some(id) {
                    tab.zoomed = None;
                }
                if tab.active == id {
                    tab.active = rest.leaves()[0].0;
                }
                tab.root = Some(rest);
                if tix == self.active {
                    let a = self.tabs[tix].active;
                    self.focus_pane(a, window, cx);
                }
                self.sync_window_title(window, cx);
                cx.notify();
            }
            None => self.remove_tab(tix, window, cx),
        }
    }

    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.remove(ix);
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        let next = if ix <= self.active { self.active.saturating_sub(1).min(self.tabs.len() - 1) } else { self.active };
        self.activate(next, window, cx);
    }

    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
        cx.notify();
    }

    fn focus_neighbor(&mut self, dir: Dir, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.zoomed = None;
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        let panes: Vec<(EntityId, Rect)> = tab
            .leaves()
            .into_iter()
            .filter_map(|v| pane_rect(&v, cx).map(|r| (v.entity_id(), r)))
            .collect();
        if let Some(id) = pick_neighbor(dir, tab.active, &panes) {
            self.focus_pane(id, window, cx);
        }
    }

    fn cycle_pane(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.zoomed = None;
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        let leaves = tab.leaves();
        if leaves.len() < 2 {
            return;
        }
        let cur = leaves.iter().position(|v| v.entity_id() == tab.active).unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(leaves.len() as isize) as usize;
        let id = leaves[next].entity_id();
        self.focus_pane(id, window, cx);
    }

    // ----- divider dragging -----------------------------------------------------------------

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(src) = self.pane_drag {
            if ev.pressed_button != Some(MouseButton::Left) {
                self.pane_drag = None;
                self.pane_drop = None;
                self.pane_drop_tab = None;
                cx.notify();
                return;
            }
            let (px_, py_) = (f32::from(ev.position.x), f32::from(ev.position.y));
            if py_ > 32.0 && self.pane_drop_tab.take().is_some() {
                cx.notify();
            }
            let target = self.tabs.get(self.active).and_then(|tab| {
                tab.leaves().into_iter().find_map(|v| {
                    let r = pane_rect(&v, cx)?;
                    let inside = px_ >= r.x && px_ <= r.x + r.w && py_ >= r.y && py_ <= r.y + r.h;
                    (inside && v.entity_id() != src).then(|| v.entity_id())
                })
            });
            let target = if py_ > 32.0 { target } else { None };
            if target != self.pane_drop {
                self.pane_drop = target;
                cx.notify();
            }
            return;
        }
        let Some(path) = self.divider_drag.clone() else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.divider_drag = None;
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let ratio = {
            let Some(root) = tab.root.as_ref() else { return };
            let Some(node @ Node::Split(split)) = root.node_at(&path) else { return };
            let Some(ext) = node.extent(&|v: &Entity<TerminalView>| pane_rect(v, cx)) else { return };
            ratio_from_drag(split.axis, ext, (f32::from(ev.position.x), f32::from(ev.position.y)))
        };
        if let Some(s) = tab.root.as_mut().and_then(|r| r.split_at_mut(&path)) {
            s.ratio = ratio;
            cx.notify();
        }
    }

    fn on_drag_end(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_drop_tab = None;
        if let Some(src) = self.pane_drag.take() {
            if let Some(dst) = self.pane_drop.take() {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.zoomed = None;
                    if let Some(root) = tab.root.as_mut() {
                        root.swap_leaves(src, dst);
                    }
                    tab.active = src;
                }
            }
            self.restore_focus(window, cx);
            cx.notify();
            return;
        }
        // Clicking the (non-focusable) divider drops keyboard focus; give it back.
        if self.divider_drag.take().is_some() {
            self.restore_focus(window, cx);
        }
    }

    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.tabs.get(self.active).map(|t| t.active) {
            self.focus_pane(id, window, cx);
        }
    }

    // ----- actions --------------------------------------------------------------------------

    fn new_tab(&mut self, _: &NewTab, w: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(w, cx);
    }
    fn close_tab(&mut self, _: &CloseTab, w: &mut Window, cx: &mut Context<Self>) {
        if self.active < self.tabs.len() {
            self.remove_tab(self.active, w, cx);
        }
    }
    fn close_pane(&mut self, _: &ClosePane, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.tabs.get(self.active).map(|t| t.active) {
            self.close_pane_by_id(id, w, cx);
        }
    }
    fn next_tab(&mut self, _: &NextTab, w: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n > 1 {
            self.activate((self.active + 1) % n, w, cx);
        }
    }
    fn prev_tab(&mut self, _: &PrevTab, w: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n > 1 {
            self.activate((self.active + n - 1) % n, w, cx);
        }
    }
    fn move_tab_left(&mut self, _: &MoveTabLeft, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active > 0 {
            self.move_tab(self.active, self.active - 1, cx);
        }
    }
    fn move_tab_right(&mut self, _: &MoveTabRight, _w: &mut Window, cx: &mut Context<Self>) {
        self.move_tab(self.active, self.active + 1, cx);
    }
    fn split_right(&mut self, _: &SplitRight, w: &mut Window, cx: &mut Context<Self>) {
        self.split(SplitAxis::Horizontal, w, cx);
    }
    fn split_down(&mut self, _: &SplitDown, w: &mut Window, cx: &mut Context<Self>) {
        self.split(SplitAxis::Vertical, w, cx);
    }
    fn focus_next_pane(&mut self, _: &FocusNextPane, w: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(1, w, cx);
    }
    fn focus_prev_pane(&mut self, _: &FocusPrevPane, w: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(-1, w, cx);
    }
    fn focus_pane_left(&mut self, _: &FocusPaneLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_neighbor(Dir::Left, w, cx);
    }
    fn focus_pane_right(&mut self, _: &FocusPaneRight, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_neighbor(Dir::Right, w, cx);
    }
    fn focus_pane_up(&mut self, _: &FocusPaneUp, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_neighbor(Dir::Up, w, cx);
    }
    fn focus_pane_down(&mut self, _: &FocusPaneDown, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_neighbor(Dir::Down, w, cx);
    }

    /// Pulls a pane (and its event subscription) out of whichever tab holds it. The tab is
    /// removed when that was its last pane. Callers must re-`activate` afterwards.
    fn take_pane(&mut self, id: EntityId) -> Option<(Entity<TerminalView>, Subscription)> {
        let tix = self.tabs.iter().position(|t| t.root().contains(id))?;
        let tab = &mut self.tabs[tix];
        let root = tab.root.take()?;
        let (rest, taken) = root.take_leaf(id);
        let Some((_, view)) = taken else {
            tab.root = rest;
            return None;
        };
        let sub = tab.subs.remove(&id)?;
        if tab.zoomed == Some(id) {
            tab.zoomed = None;
        }
        match rest {
            Some(r) => {
                if tab.active == id {
                    tab.active = r.leaves()[0].0;
                }
                tab.root = Some(r);
            }
            None => {
                self.tabs.remove(tix);
                if tix < self.active || self.active >= self.tabs.len() {
                    self.active = self.active.saturating_sub(1).min(self.tabs.len().saturating_sub(1));
                }
            }
        }
        Some((view, sub))
    }

    /// Drops a dragged pane onto a tab: it joins that tab as a new split.
    fn move_pane_to_tab(&mut self, pane: EntityId, dest_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest_key) = self.tabs.get(dest_ix).map(|t| t.active) else { return };
        if self.tabs.get(dest_ix).is_some_and(|t| t.root().contains(pane)) {
            return; // same tab: nothing to do
        }
        let Some((view, sub)) = self.take_pane(pane) else { return };
        let Some(dix) = self.tabs.iter().position(|t| t.root().contains(dest_key)) else { return };
        let tab = &mut self.tabs[dix];
        tab.zoomed = None;
        if let Some(root) = tab.root.as_mut() {
            root.split_leaf(dest_key, SplitAxis::Horizontal, pane, view);
        }
        tab.subs.insert(pane, sub);
        tab.active = pane;
        self.activate(dix, window, cx);
    }

    /// Drops a dragged pane onto `+`: it becomes a tab of its own.
    fn move_pane_to_new_tab(&mut self, pane: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.iter().any(|t| t.root().contains(pane) && t.leaves().len() == 1) {
            return; // already alone in its tab
        }
        let Some((view, sub)) = self.take_pane(pane) else { return };
        let mut subs = HashMap::new();
        subs.insert(pane, sub);
        self.tabs.push(Tab { root: Some(Node::leaf(pane, view)), active: pane, subs, zoomed: None });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Removes a pane from this window, packaged for another one.
    fn detach_pane(&mut self, pane: EntityId, cx: &mut Context<Self>) -> Option<Detached> {
        let (view, sub) = self.take_pane(pane)?;
        drop(sub);
        let (session, title) = {
            let v = view.read(cx);
            (v.session(), v.title())
        };
        Some(Detached { root: PNode::leaf((), (session, title)), active_index: 0 })
    }

    fn active_pane_id(&self) -> Option<EntityId> {
        self.tabs.get(self.active).map(|t| t.active)
    }

    fn after_pane_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            window.remove_window();
        } else {
            let a = self.active.min(self.tabs.len() - 1);
            self.activate(a, window, cx);
        }
    }

    fn move_pane_to_new_window(&mut self, _: &MovePaneToNewWindow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_pane_id() else { return };
        // A window's only pane would just reopen as an identical window.
        if self.tabs.len() == 1 && self.tabs[0].leaves().len() == 1 {
            return;
        }
        let Some(detached) = self.detach_pane(id, cx) else { return };
        self.after_pane_left(window, cx);
        let loaded = self.current_loaded();
        open_window(cx, loaded, Vec::new(), Some(detached));
    }

    /// Sends the active pane to the next other window (as a new tab), or to a new window.
    fn move_pane_to_next_window(&mut self, _: &MovePaneToNextWindow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_pane_id() else { return };
        let me = window.window_handle().window_id();
        let target = cx
            .windows()
            .into_iter()
            .filter(|h| h.window_id() != me)
            .find_map(|h| h.downcast::<Workspace>());
        let Some(target) = target else {
            return self.move_pane_to_new_window(&MovePaneToNewWindow, window, cx);
        };
        let Some(detached) = self.detach_pane(id, cx) else { return };
        self.after_pane_left(window, cx);
        let _ = target.update(cx, |ws, window, cx| {
            ws.adopt_tab(detached, window, cx);
            window.activate_window();
        });
    }

    fn toggle_pane_zoom(&mut self, _: &TogglePaneZoom, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let multi = tab.leaves().len() > 1;
            tab.zoomed = match tab.zoomed {
                Some(_) => None,
                None if multi => Some(tab.active),
                None => None,
            };
            cx.notify();
        }
    }

    fn swap_pane(&mut self, dir: Dir, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let panes: Vec<(EntityId, Rect)> =
            tab.leaves().into_iter().filter_map(|v| pane_rect(&v, cx).map(|r| (v.entity_id(), r))).collect();
        let (active, target) = (tab.active, pick_neighbor(dir, tab.active, &panes));
        if let Some(target) = target {
            let tab = &mut self.tabs[self.active];
            tab.zoomed = None;
            if let Some(root) = tab.root.as_mut() {
                root.swap_leaves(active, target);
            }
            cx.notify();
        }
    }

    fn swap_pane_left(&mut self, _: &SwapPaneLeft, _w: &mut Window, cx: &mut Context<Self>) {
        self.swap_pane(Dir::Left, cx);
    }
    fn swap_pane_right(&mut self, _: &SwapPaneRight, _w: &mut Window, cx: &mut Context<Self>) {
        self.swap_pane(Dir::Right, cx);
    }
    fn swap_pane_up(&mut self, _: &SwapPaneUp, _w: &mut Window, cx: &mut Context<Self>) {
        self.swap_pane(Dir::Up, cx);
    }
    fn swap_pane_down(&mut self, _: &SwapPaneDown, _w: &mut Window, cx: &mut Context<Self>) {
        self.swap_pane(Dir::Down, cx);
    }

    fn rotate_split(&mut self, _: &RotateSplit, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let active = tab.active;
            if let Some(root) = tab.root.as_mut() {
                if root.toggle_parent_axis(active) {
                    cx.notify();
                }
            }
        }
    }

    fn current_loaded(&self) -> LoadedConfig {
        LoadedConfig { config: self.config.clone(), path: None, warnings: Vec::new(), error: None }
    }

    fn new_window(&mut self, _: &NewWindow, _w: &mut Window, cx: &mut Context<Self>) {
        let loaded = self.current_loaded();
        open_window(cx, loaded, Vec::new(), None);
    }

    /// Moves the active tab — with its running shells, scrollback and images — to a new window.
    fn move_tab_to_new_window(&mut self, _: &MoveTabToNewWindow, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || self.active >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(self.active);
        let Tab { root, active, subs, .. } = tab;
        let root = root.expect("root");
        let active_index = root.leaves().iter().position(|(k, _)| *k == active).unwrap_or(0);
        let detached_root = root.map_leaves(&mut |_, view: Entity<TerminalView>| {
            let v = view.read(cx);
            ((), (v.session(), v.title()))
        });
        drop(subs);
        let next = self.active.min(self.tabs.len() - 1);
        self.activate(next, window, cx);
        let loaded = self.current_loaded();
        open_window(cx, loaded, Vec::new(), Some(Detached { root: detached_root, active_index }));
    }

    fn reload_config(&mut self, _: &ReloadConfig, window: &mut Window, cx: &mut Context<Self>) {
        let loaded = Config::load();
        self.notices.clear();
        if let Some(e) = &loaded.error {
            self.notices.push(format!("Config error (keeping previous settings): {e}"));
            cx.notify();
            return;
        }
        self.notices.extend(loaded.warnings.iter().cloned());
        self.config = loaded.config;
        self.theme = build_theme(&self.config, &mut self.notices);
        let mut font_notices = Vec::new();
        self.font_family = resolve_font(&self.config, window, &mut font_notices);
        self.notices.extend(font_notices);
        let key_warnings = keymap::apply(cx, &self.config.keybindings);
        self.notices.extend(key_warnings);
        for tab in &self.tabs {
            for pane in tab.leaves() {
                let (config, theme, family) = (self.config.clone(), self.theme.clone(), self.font_family.clone());
                pane.update(cx, |v, cx| v.apply_config(&config, theme, family, cx));
            }
        }
        self.notices.push("Configuration reloaded (shell changes apply to new panes).".into());
        cx.notify();
    }

    fn open_config(&mut self, _: &OpenConfig, _window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = Config::write_default_if_missing() {
            self.notices.push(format!("Cannot create config file: {e}"));
        }
        if let Some(path) = Config::default_path() {
            cx.open_with_system(&path);
        }
        cx.notify();
    }

    // ----- rendering ------------------------------------------------------------------------

    fn render_node(
        &self,
        node: &Node,
        path: Vec<bool>,
        active: EntityId,
        multi: bool,
        accent: Hsla,
        divider: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Leaf(_, view) => {
                let mut leaf = div()
                    .size_full()
                    .relative()
                    .border_1()
                    .border_color(if multi && view.entity_id() == active { accent } else { transparent_black() })
                    .child(view.clone());
                if self.pane_drop == Some(view.entity_id()) {
                    leaf = leaf.child(div().absolute().top_0().left_0().size_full().bg(rgba(0x3b8eea55)));
                }
                if self.pane_drag == Some(view.entity_id()) {
                    leaf = leaf.child(div().absolute().top_0().left_0().size_full().bg(rgba(0x00000066)));
                }
                leaf.into_any_element()
            }
            Node::Split(s) => {
                let horizontal = s.axis == SplitAxis::Horizontal;
                let mut pa = path.clone();
                pa.push(false);
                let mut pb = path.clone();
                pb.push(true);
                let a = self.render_node(&s.a, pa, active, multi, accent, divider, cx);
                let b = self.render_node(&s.b, pb, active, multi, accent, divider, cx);

                let mut a_wrap = div().flex_none().min_w_0().min_h_0().overflow_hidden().child(a);
                a_wrap = if horizontal { a_wrap.w(relative(s.ratio)).h_full() } else { a_wrap.h(relative(s.ratio)).w_full() };

                let drag_path = path;
                let mut bar = div()
                    .flex_none()
                    .bg(divider)
                    .hover(|st| st.bg(accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _w, cx| {
                            this.divider_drag = Some(drag_path.clone());
                            cx.stop_propagation();
                        }),
                    );
                bar = if horizontal {
                    bar.w(px(DIVIDER)).h_full().cursor(CursorStyle::ResizeLeftRight)
                } else {
                    bar.h(px(DIVIDER)).w_full().cursor(CursorStyle::ResizeUpDown)
                };
                let b_wrap = div().flex_1().min_w_0().min_h_0().overflow_hidden().child(b);

                let c = div().size_full().flex().overflow_hidden();
                let c = if horizontal { c.flex_row() } else { c.flex_col() };
                c.child(a_wrap).child(bar).child(b_wrap).into_any_element()
            }
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = self.theme.background;
        let is_dark = (bg.r as u32 + bg.g as u32 + bg.b as u32) / 3 < 128;
        let bar_bg = shade(bg, if is_dark { -10 } else { -14 });
        let fg = self.theme.foreground;
        let dim_fg = shade(fg, if (fg.r as u32 + fg.g as u32 + fg.b as u32) / 3 > 128 { -70 } else { 70 });
        let accent = hsla(niu_term::Rgb { r: 0x3b, g: 0x8e, b: 0xea });
        let divider = hsla(shade(bg, if is_dark { 30 } else { -30 }));

        let mut bar = div().flex().flex_row().items_center().h(px(32.)).w_full().bg(hsla(bar_bg)).px_1().gap_1();
        for (ix, tab) in self.tabs.iter().enumerate() {
            let is_active = ix == self.active;
            let title = self.tab_label(tab, cx);
            let pane_id = tab.active;
            let dragged = DraggedTab { ix, title: title.clone() };
            bar = bar.child(
                div()
                    .id(("tab", ix))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(26.))
                    .max_w(px(220.))
                    .rounded_t_md()
                    .overflow_hidden()
                    .cursor_pointer()
                    .text_sm()
                    .bg(if self.pane_drop_tab == Some(ix) {
                        gpui::rgba(0x3b8eea88).into()
                    } else if is_active {
                        hsla(bg)
                    } else {
                        hsla(bar_bg)
                    })
                    .text_color(hsla(if is_active { fg } else { dim_fg }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.activate(ix, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.remove_tab(ix, window, cx)),
                    )
                    .on_drag(dragged, |d, pos, _w, cx| {
                        let title = d.title.clone();
                        cx.new(|_| DragPreview { title, position: pos })
                    })
                    .drag_over::<DraggedTab>(|s, _, _, _| s.bg(rgba(0x3b8eea55)))
                    .on_drop(cx.listener(move |this, d: &DraggedTab, w, cx| {
                        this.move_tab(d.ix, ix, cx);
                        this.restore_focus(w, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _w, cx| {
                        if this.pane_drag.is_some() && this.pane_drop_tab != Some(ix) {
                            this.pane_drop_tab = Some(ix);
                            this.pane_drop = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                            if let Some(src) = this.pane_drag.take() {
                                this.pane_drop = None;
                                this.pane_drop_tab = None;
                                this.move_pane_to_tab(src, ix, window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .child(div().flex_1().overflow_hidden().child(title))
                    .child(
                        div()
                            .px_1()
                            .rounded_sm()
                            .hover(|s| s.bg(rgba(0xffffff22)))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    this.close_pane_tab(pane_id, ix, window, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            );
        }
        bar = bar.child(
            div()
                .px_2()
                .h(px(26.))
                .flex()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .text_color(hsla(dim_fg))
                .hover(|s| s.bg(rgba(0xffffff22)))
                .when(self.pane_drop_tab == Some(usize::MAX), |d| d.bg(rgba(0x3b8eea88)))
                .child("+")
                .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _w, cx| {
                    if this.pane_drag.is_some() && this.pane_drop_tab != Some(usize::MAX) {
                        this.pane_drop_tab = Some(usize::MAX);
                        this.pane_drop = None;
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, window, cx| {
                        if let Some(src) = this.pane_drag.take() {
                            this.pane_drop = None;
                            this.pane_drop_tab = None;
                            this.move_pane_to_new_tab(src, window, cx);
                            cx.stop_propagation();
                        }
                    }),
                )
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, w, cx| this.add_tab(w, cx))),
        );

        let mut root = div()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(bg))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::close_pane))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::move_tab_left))
            .on_action(cx.listener(Self::move_tab_right))
            .on_action(cx.listener(Self::split_right))
            .on_action(cx.listener(Self::split_down))
            .on_action(cx.listener(Self::focus_next_pane))
            .on_action(cx.listener(Self::focus_prev_pane))
            .on_action(cx.listener(Self::focus_pane_left))
            .on_action(cx.listener(Self::focus_pane_right))
            .on_action(cx.listener(Self::focus_pane_up))
            .on_action(cx.listener(Self::focus_pane_down))
            .on_action(cx.listener(Self::toggle_pane_zoom))
            .on_action(cx.listener(Self::swap_pane_left))
            .on_action(cx.listener(Self::swap_pane_right))
            .on_action(cx.listener(Self::swap_pane_up))
            .on_action(cx.listener(Self::swap_pane_down))
            .on_action(cx.listener(Self::rotate_split))
            .on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::move_tab_to_new_window))
            .on_action(cx.listener(Self::move_pane_to_new_window))
            .on_action(cx.listener(Self::move_pane_to_next_window))
            .on_action(cx.listener(Self::reload_config))
            .on_action(cx.listener(Self::open_config))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_drag_end))
            .child(bar);

        if !self.notices.is_empty() {
            let text = self.notices.join("  ·  ");
            root = root.child(
                div()
                    .w_full()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .bg(rgb(0x5a4a12))
                    .text_color(rgb(0xfff2c2))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, w, cx| {
                            this.notices.clear();
                            this.restore_focus(w, cx);
                            cx.notify();
                        }),
                    )
                    .child(format!("{text}   (click to dismiss)")),
            );
        }

        if self.tabs.get(self.active).is_some() {
            let (active, multi) = {
                let t = &self.tabs[self.active];
                (t.active, t.leaves().len() > 1)
            };
            let body = self.render_active_tree(active, multi, accent, divider, cx);
            root = root.child(div().flex_1().min_h_0().w_full().child(body));
        } else {
            root = root.child(
                div().flex_1().flex().items_center().justify_center().text_color(hsla(dim_fg)).child("No open tabs — press Ctrl+Shift+T"),
            );
        }
        root
    }
}

impl Workspace {
    fn render_active_tree(&mut self, active: EntityId, multi: bool, accent: Hsla, divider: Hsla, cx: &mut Context<Self>) -> AnyElement {
        // Temporarily move the root out so `render_node` can borrow `self` immutably.
        let ix = self.active;
        if let Some(z) = self.tabs[ix].zoomed {
            if let Some(view) = self.tabs[ix].leaves().into_iter().find(|v| v.entity_id() == z) {
                return div().size_full().child(view).into_any_element();
            }
        }
        let root = self.tabs[ix].root.take().expect("root");
        let el = self.render_node(&root, Vec::new(), active, multi, accent, divider, cx);
        self.tabs[ix].root = Some(root);
        el
    }

    /// The tab's "×": closes the whole tab when it has one pane, otherwise only that pane.
    fn close_pane_tab(&mut self, pane: EntityId, tab_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let multi = self.tabs.get(tab_ix).map_or(false, |t| t.leaves().len() > 1);
        if multi {
            self.remove_tab(tab_ix, window, cx);
        } else {
            self.close_pane_by_id(pane, window, cx);
        }
    }
}
