//! `niu-term`: UI-framework-agnostic terminal core.
//!
//! Layers:
//! * [`session`]  – PTY (ConPTY on Windows) + VT emulator + event loop
//! * [`snapshot`] – immutable, render-ready view of the visible grid
//! * [`keys`] / [`mouse`] – pure encoders from UI input to terminal bytes
//! * [`config`] / [`theme`] / [`shell`] – user configuration and shell discovery
//!
//! Nothing in this crate depends on gpui, so it can be unit-tested headless.

pub mod colortest;
pub mod config;
pub mod images;
pub mod io_loop;
pub mod sixel;
pub mod fonts;
pub mod keymap;
pub mod keys;
pub mod mouse;
pub mod panes;
pub mod scroll;
pub mod session;
pub mod shell;
pub mod snapshot;
pub mod stream;
pub mod theme;
pub mod url;

pub use alacritty_terminal::term::TermMode;
pub use alacritty_terminal::vte::ansi::Rgb;

pub use config::{Config, LoadedConfig};
pub use keys::{Key, KeyEvent, KeyKind, ModKey, Mods, NamedKey};
pub use session::{GridPos, SelectionKind, Session, SessionEvent, SessionOptions};
pub use snapshot::Snapshot;
pub use theme::Theme;
