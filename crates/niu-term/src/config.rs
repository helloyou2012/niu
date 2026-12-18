//! User configuration (`config.toml`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const APP_DIR: &str = "niu-terminal";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub shell: ShellConfig,
    pub font: FontConfig,
    pub terminal: TerminalConfig,
    pub theme: ThemeConfig,
    pub window: WindowConfig,
    /// `"ctrl-shift-t" = "new_tab"`; use `"none"` to unbind a default.
    pub keybindings: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ShellConfig {
    /// Program to run. Default: auto-detect `niu.exe`, then fall back to the system shell.
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FontConfig {
    pub family: String,
    pub size: f32,
    /// Multiplier applied to the font's natural line height.
    pub line_height: f32,
    /// Programming ligatures (`=>`, `!=`, …) when the font provides them.
    pub ligatures: bool,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self { family: "Cascadia Mono".into(), size: 14.0, line_height: 1.2, ligatures: true }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyleConfig {
    #[default]
    Block,
    Underline,
    Beam,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Osc52Config {
    Disabled,
    #[default]
    CopyOnly,
    PasteOnly,
    CopyPaste,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RightClick {
    /// Copy if there is a selection, otherwise paste (Windows Terminal behaviour).
    #[default]
    CopyOrPaste,
    Paste,
    Ignore,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalConfig {
    pub scrollback: usize,
    pub cursor_style: CursorStyleConfig,
    pub cursor_blink: bool,
    pub copy_on_select: bool,
    pub confirm_multiline_paste: bool,
    pub osc52: Osc52Config,
    pub bold_is_bright: bool,
    /// Alt+key sends ESC-prefixed sequences (readline meta bindings).
    pub alt_sends_escape: bool,
    /// Lines scrolled per wheel notch.
    pub scroll_lines: f32,
    pub right_click: RightClick,
    /// Open hyperlinks with Ctrl+Click.
    pub ctrl_click_opens_links: bool,
    /// Let programs enable the kitty keyboard protocol (CSI u key reporting).
    pub kitty_keyboard: bool,
    /// Show inline images (sixel, iTerm2 `OSC 1337`, kitty graphics).
    pub images: bool,
    /// New tabs start in the active pane's directory (splits always do).
    pub inherit_cwd_for_tabs: bool,
    /// WCAG contrast ratio enforced between text and its background (1.0 = off, 4.5 = AA).
    pub minimum_contrast: f32,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            scrollback: 10_000,
            cursor_style: CursorStyleConfig::Block,
            cursor_blink: true,
            copy_on_select: false,
            confirm_multiline_paste: true,
            osc52: Osc52Config::CopyOnly,
            bold_is_bright: false,
            alt_sends_escape: true,
            scroll_lines: 3.0,
            right_click: RightClick::CopyOrPaste,
            ctrl_click_opens_links: true,
            kitty_keyboard: true,
            images: true,
            inherit_cwd_for_tabs: false,
            minimum_contrast: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    pub name: String,
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub cursor: Option<String>,
    pub selection: Option<String>,
    pub ansi: Option<Vec<String>>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "niu-dark".into(),
            foreground: None,
            background: None,
            cursor: None,
            selection: None,
            ansi: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct WindowConfig {
    pub width: f32,
    pub height: f32,
    pub padding: f32,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self { width: 1000.0, height: 640.0, padding: 6.0 }
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(toml::de::Error),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "cannot read config: {e}"),
            ConfigError::Parse(e) => write!(f, "invalid config: {e}"),
        }
    }
}
impl std::error::Error for ConfigError {}

/// Result of [`Config::load`]: always usable, with diagnostics for the UI to surface.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub path: Option<PathBuf>,
    /// Non-fatal problems (clamped values, unknown theme, ...).
    pub warnings: Vec<String>,
    /// Fatal parse error; `config` is then the defaults.
    pub error: Option<String>,
}

impl Config {
    pub fn config_dir() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .map(|p| p.join(APP_DIR))
        }
    }

    pub fn default_path() -> Option<PathBuf> {
        Self::config_dir().map(|d| d.join("config.toml"))
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        toml::from_str(text).map_err(ConfigError::Parse)
    }

    pub fn load_from(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(ConfigError::Io)?;
        Self::parse(&text)
    }

    /// Loads the user config. A missing file yields defaults silently; a broken file yields
    /// defaults plus `error` so the UI can tell the user instead of crashing.
    pub fn load() -> LoadedConfig {
        let path = Self::default_path();
        let mut out = LoadedConfig { config: Config::default(), path: path.clone(), warnings: vec![], error: None };
        let Some(p) = path else { return out };
        match std::fs::read_to_string(&p) {
            Ok(text) => match Self::parse(&text) {
                Ok(c) => out.config = c,
                Err(e) => out.error = Some(e.to_string()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => out.error = Some(ConfigError::Io(e).to_string()),
        }
        out.warnings = out.config.sanitize();
        out
    }

    /// Clamps out-of-range values, returning human-readable warnings.
    pub fn sanitize(&mut self) -> Vec<String> {
        let mut w = Vec::new();
        let mut clamp = |name: &str, v: &mut f32, lo: f32, hi: f32| {
            if !v.is_finite() || *v < lo || *v > hi {
                let nv = if v.is_finite() { v.clamp(lo, hi) } else { lo };
                w.push(format!("{name} = {v} out of range [{lo}, {hi}]; using {nv}"));
                *v = nv;
            }
        };
        clamp("font.size", &mut self.font.size, 6.0, 72.0);
        clamp("terminal.minimum_contrast", &mut self.terminal.minimum_contrast, 1.0, 21.0);
        clamp("font.line_height", &mut self.font.line_height, 1.0, 2.5);
        clamp("terminal.scroll_lines", &mut self.terminal.scroll_lines, 0.25, 50.0);
        clamp("window.padding", &mut self.window.padding, 0.0, 64.0);
        clamp("window.width", &mut self.window.width, 320.0, 16384.0);
        clamp("window.height", &mut self.window.height, 200.0, 16384.0);
        if self.terminal.scrollback > 100_000 {
            w.push(format!("terminal.scrollback = {} too large; using 100000", self.terminal.scrollback));
            self.terminal.scrollback = 100_000;
        }
        w
    }

    /// Writes a commented template if no config exists yet. Returns the path written.
    pub fn write_default_if_missing() -> std::io::Result<Option<PathBuf>> {
        let Some(path) = Self::default_path() else { return Ok(None) };
        if path.exists() {
            return Ok(None);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, DEFAULT_CONFIG_TOML)?;
        Ok(Some(path))
    }
}

pub const DEFAULT_CONFIG_TOML: &str = r##"# niu-terminal configuration

[shell]
# program = "C:\\Users\\you\\AppData\\Local\\niubash\\niu.exe"   # default: auto-detect niu.exe
# args = []
# working_directory = "C:\\Users\\you\\code"
# env = { EDITOR = "nvim" }

[font]
family = "Cascadia Mono"
size = 14.0
line_height = 1.2
ligatures = true

[terminal]
scrollback = 10000
cursor_style = "block"          # block | underline | beam
cursor_blink = true
copy_on_select = false
confirm_multiline_paste = true
osc52 = "copy-only"             # disabled | copy-only | paste-only | copy-paste
bold_is_bright = false
alt_sends_escape = true
scroll_lines = 3.0
right_click = "copy-or-paste"   # copy-or-paste | paste | ignore
ctrl_click_opens_links = true
kitty_keyboard = true           # kitty keyboard protocol (CSI u)
images = true                   # sixel / iTerm2 / kitty graphics
inherit_cwd_for_tabs = false    # needs the shell to report its directory (OSC 7 / 9;9) on Windows
minimum_contrast = 1.0          # 1 = off, 4.5 = WCAG AA readability

[theme]
name = "niu-dark"               # niu-dark | niu-light | one-dark | solarized-dark | dracula
# foreground = "#d4d4d4"
# background = "#1e1e1e"
# ansi = ["#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
#         "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#ffffff"]

[window]
width = 1000
height = 640
padding = 6

# Override or remove default shortcuts: keystroke = action | "none"
# Actions: copy paste select_all find zoom_in zoom_out zoom_reset scroll_page_up
#   scroll_page_down scroll_to_top scroll_to_bottom clear_scrollback new_tab close_tab
#   next_tab prev_tab split_right split_down close_pane focus_next_pane focus_prev_pane
#   focus_pane_left focus_pane_right focus_pane_up focus_pane_down move_tab_left
#   move_tab_right toggle_pane_zoom swap_pane_left swap_pane_right swap_pane_up swap_pane_down
#   rotate_split new_window move_tab_to_new_window move_pane_to_new_window
#   move_pane_to_next_window prev_prompt next_prompt reload_config open_config
[keybindings]
# "ctrl-shift-t" = "new_tab"
# "ctrl-shift-w" = "none"
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_template_parses_and_equals_defaults() {
        let c = Config::parse(DEFAULT_CONFIG_TOML).expect("template must parse");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn unknown_key_is_an_error_not_silently_ignored() {
        let e = Config::parse("[font]\nsise = 12").unwrap_err();
        assert!(e.to_string().contains("sise"), "{e}");
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let c = Config::parse("[font]\nsize = 18").unwrap();
        assert_eq!(c.font.size, 18.0);
        assert_eq!(c.font.family, "Cascadia Mono");
    }

    #[test]
    fn sanitize_clamps() {
        let mut c = Config::default();
        c.font.size = 500.0;
        c.terminal.scrollback = 10_000_000;
        let w = c.sanitize();
        assert_eq!(w.len(), 2);
        assert_eq!(c.font.size, 72.0);
        assert_eq!(c.terminal.scrollback, 100_000);
    }
}
