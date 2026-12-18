//! Default shortcuts and user overrides (`[keybindings]` in config.toml).
//!
//! Pure data + merge logic so it can be unit-tested without a UI. The app maps the resulting
//! `(keystroke, action)` pairs onto gpui key bindings.

use std::collections::BTreeMap;

/// `(action name, key context it applies in)`.
pub const ACTIONS: &[(&str, &str)] = &[
    ("copy", "Terminal"),
    ("paste", "Terminal"),
    ("select_all", "Terminal"),
    ("find", "Terminal"),
    ("zoom_in", "Terminal"),
    ("zoom_out", "Terminal"),
    ("zoom_reset", "Terminal"),
    ("scroll_page_up", "Terminal"),
    ("scroll_page_down", "Terminal"),
    ("scroll_to_top", "Terminal"),
    ("scroll_to_bottom", "Terminal"),
    ("clear_scrollback", "Terminal"),
    ("prev_prompt", "Terminal"),
    ("next_prompt", "Terminal"),
    ("new_tab", "Workspace"),
    ("close_tab", "Workspace"),
    ("next_tab", "Workspace"),
    ("prev_tab", "Workspace"),
    ("move_tab_left", "Workspace"),
    ("move_tab_right", "Workspace"),
    ("split_right", "Workspace"),
    ("split_down", "Workspace"),
    ("close_pane", "Workspace"),
    ("focus_next_pane", "Workspace"),
    ("focus_prev_pane", "Workspace"),
    ("focus_pane_left", "Workspace"),
    ("focus_pane_right", "Workspace"),
    ("focus_pane_up", "Workspace"),
    ("focus_pane_down", "Workspace"),
    ("toggle_pane_zoom", "Workspace"),
    ("swap_pane_left", "Workspace"),
    ("swap_pane_right", "Workspace"),
    ("swap_pane_up", "Workspace"),
    ("swap_pane_down", "Workspace"),
    ("rotate_split", "Workspace"),
    ("new_window", "Workspace"),
    ("move_pane_to_new_window", "Workspace"),
    ("move_pane_to_next_window", "Workspace"),
    ("move_tab_to_new_window", "Workspace"),
    ("reload_config", "Workspace"),
    ("open_config", "Workspace"),
];

pub const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("ctrl-shift-c", "copy"),
    ("ctrl-insert", "copy"),
    ("ctrl-shift-v", "paste"),
    ("shift-insert", "paste"),
    ("ctrl-shift-a", "select_all"),
    ("ctrl-shift-f", "find"),
    ("ctrl-=", "zoom_in"),
    ("ctrl-shift-=", "zoom_in"),
    ("ctrl--", "zoom_out"),
    ("ctrl-0", "zoom_reset"),
    ("shift-pageup", "scroll_page_up"),
    ("shift-pagedown", "scroll_page_down"),
    ("ctrl-shift-home", "scroll_to_top"),
    ("ctrl-shift-end", "scroll_to_bottom"),
    ("ctrl-shift-k", "clear_scrollback"),
    ("ctrl-shift-up", "prev_prompt"),
    ("ctrl-shift-down", "next_prompt"),
    ("ctrl-shift-t", "new_tab"),
    ("ctrl-shift-alt-w", "close_tab"),
    ("ctrl-tab", "next_tab"),
    ("ctrl-shift-tab", "prev_tab"),
    ("ctrl-pagedown", "next_tab"),
    ("ctrl-pageup", "prev_tab"),
    ("ctrl-shift-pageup", "move_tab_left"),
    ("ctrl-shift-pagedown", "move_tab_right"),
    ("ctrl-shift-d", "split_right"),
    ("ctrl-shift-e", "split_down"),
    ("ctrl-shift-w", "close_pane"),
    ("ctrl-shift-]", "focus_next_pane"),
    ("ctrl-shift-[", "focus_prev_pane"),
    ("ctrl-alt-left", "focus_pane_left"),
    ("ctrl-alt-right", "focus_pane_right"),
    ("ctrl-alt-up", "focus_pane_up"),
    ("ctrl-alt-down", "focus_pane_down"),
    ("ctrl-shift-enter", "toggle_pane_zoom"),
    ("ctrl-alt-shift-left", "swap_pane_left"),
    ("ctrl-alt-shift-right", "swap_pane_right"),
    ("ctrl-alt-shift-up", "swap_pane_up"),
    ("ctrl-alt-shift-down", "swap_pane_down"),
    ("ctrl-shift-r", "rotate_split"),
    ("ctrl-shift-n", "new_window"),
    ("ctrl-alt-shift-n", "move_tab_to_new_window"),
    ("ctrl-alt-shift-p", "move_pane_to_new_window"),
    ("ctrl-alt-shift-o", "move_pane_to_next_window"),
    ("ctrl-,", "open_config"),
    ("ctrl-shift-,", "reload_config"),
];

pub fn context_of(action: &str) -> Option<&'static str> {
    ACTIONS.iter().find(|(n, _)| *n == action).map(|(_, c)| *c)
}

/// `new_tab` → `niu::NewTab` (the name gpui registers via `actions!(niu, [...])`).
pub fn gpui_action_name(action: &str) -> String {
    let camel: String = action
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        })
        .collect();
    format!("niu::{camel}")
}

fn normalize_keys(k: &str) -> String {
    k.split_whitespace().map(|s| s.to_ascii_lowercase()).collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// `(keystrokes, action)` sorted by keystroke.
    pub bindings: Vec<(String, String)>,
    pub warnings: Vec<String>,
}

/// Applies user overrides on top of the defaults. `"none"` (or an empty string) unbinds.
pub fn merge(user: &BTreeMap<String, String>) -> Merged {
    let mut map: BTreeMap<String, String> =
        DEFAULT_BINDINGS.iter().map(|(k, a)| (k.to_string(), a.to_string())).collect();
    let mut warnings = Vec::new();
    for (keys, action) in user {
        let keys = normalize_keys(keys);
        let action = action.trim();
        if keys.is_empty() {
            warnings.push("keybindings: empty keystroke ignored".into());
            continue;
        }
        if action.is_empty() || action.eq_ignore_ascii_case("none") {
            map.remove(&keys);
        } else if context_of(action).is_some() {
            map.insert(keys, action.to_string());
        } else {
            warnings.push(format!("keybindings: unknown action `{action}` for `{keys}`"));
        }
    }
    Merged { bindings: map.into_iter().collect(), warnings }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_targets_a_known_action_and_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for (k, a) in DEFAULT_BINDINGS {
            assert!(context_of(a).is_some(), "{a}");
            assert!(seen.insert(*k), "duplicate default {k}");
        }
        for (a, _) in ACTIONS {
            assert!(
                DEFAULT_BINDINGS.iter().any(|(_, x)| x == a),
                "action `{a}` has no default shortcut"
            );
        }
    }

    #[test]
    fn gpui_names() {
        assert_eq!(gpui_action_name("new_tab"), "niu::NewTab");
        assert_eq!(gpui_action_name("focus_pane_left"), "niu::FocusPaneLeft");
        assert_eq!(gpui_action_name("copy"), "niu::Copy");
    }

    #[test]
    fn user_overrides_unbind_and_report_unknowns() {
        let mut u = BTreeMap::new();
        u.insert("Ctrl-Shift-T".to_string(), "none".to_string());
        u.insert("ctrl-n".to_string(), "new_tab".to_string());
        u.insert("ctrl-q".to_string(), "explode".to_string());
        u.insert("ctrl-shift-c".to_string(), "paste".to_string());
        let m = merge(&u);
        assert!(!m.bindings.iter().any(|(k, _)| k == "ctrl-shift-t"));
        assert!(m.bindings.contains(&("ctrl-n".into(), "new_tab".into())));
        assert!(m.bindings.contains(&("ctrl-shift-c".into(), "paste".into())));
        assert_eq!(m.warnings.len(), 1);
        assert!(m.warnings[0].contains("explode"));
    }

    #[test]
    fn no_overrides_gives_defaults() {
        let m = merge(&BTreeMap::new());
        assert_eq!(m.bindings.len(), DEFAULT_BINDINGS.len());
        assert!(m.warnings.is_empty());
    }
}
