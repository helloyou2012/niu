//! Installs gpui key bindings from [`niu_term::keymap`] (defaults + `[keybindings]` overrides).

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui::{App, KeyBinding, KeyBindingContextPredicate};
use niu_term::keymap::{context_of, gpui_action_name, merge};

/// Replaces all key bindings; returns human-readable warnings for the UI.
pub fn apply(cx: &mut App, user: &BTreeMap<String, String>) -> Vec<String> {
    let merged = merge(user);
    let mut warnings = merged.warnings;
    let mut bindings = Vec::new();
    for (keys, action) in &merged.bindings {
        let Some(context) = context_of(action) else { continue };
        let built = match cx.build_action(&gpui_action_name(action), None) {
            Ok(a) => a,
            Err(e) => {
                warnings.push(format!("keybindings: cannot bind `{action}`: {e}"));
                continue;
            }
        };
        let predicate = match KeyBindingContextPredicate::parse(context) {
            Ok(p) => Rc::new(p),
            Err(e) => {
                warnings.push(format!("keybindings: bad context for `{action}`: {e}"));
                continue;
            }
        };
        match KeyBinding::load(keys, built, Some(predicate), false, None, cx) {
            Ok(b) => bindings.push(b),
            Err(e) => warnings.push(format!("keybindings: invalid keystroke `{keys}`: {e}")),
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    warnings
}
