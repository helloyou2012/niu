//! gpui ⇄ niu-term type conversions.

use gpui::{rgb, Hsla, Keystroke, Modifiers};
use niu_term::{Key, KeyEvent, KeyKind, Mods, NamedKey, Rgb};

pub fn hsla(c: Rgb) -> Hsla {
    rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

pub fn mods(m: &Modifiers) -> Mods {
    Mods { shift: m.shift, ctrl: m.control, alt: m.alt, logo: m.platform }
}

/// Lightens (`amount > 0`) or darkens (`amount < 0`) a color; used for UI chrome.
pub fn shade(c: Rgb, amount: i16) -> Rgb {
    let f = |v: u8| (v as i16 + amount).clamp(0, 255) as u8;
    Rgb { r: f(c.r), g: f(c.g), b: f(c.b) }
}

/// Maps a gpui keystroke onto a terminal [`Key`]. `None` for keys the terminal never sees.
pub fn key_from(ks: &Keystroke) -> Option<Key> {
    let named = match ks.key.as_str() {
        "enter" => Some(NamedKey::Enter),
        "tab" => Some(NamedKey::Tab),
        "backspace" => Some(NamedKey::Backspace),
        "escape" => Some(NamedKey::Escape),
        "space" => Some(NamedKey::Space),
        "up" => Some(NamedKey::Up),
        "down" => Some(NamedKey::Down),
        "left" => Some(NamedKey::Left),
        "right" => Some(NamedKey::Right),
        "home" => Some(NamedKey::Home),
        "end" => Some(NamedKey::End),
        "pageup" => Some(NamedKey::PageUp),
        "pagedown" => Some(NamedKey::PageDown),
        "insert" => Some(NamedKey::Insert),
        "delete" => Some(NamedKey::Delete),
        k if k.len() >= 2 && k.starts_with('f') => k[1..].parse::<u8>().ok().filter(|n| (1..=20).contains(n)).map(NamedKey::F),
        _ => None,
    };
    if let Some(n) = named {
        return Some(Key::Named(n));
    }
    let mut chars = ks.key.chars();
    let base = chars.next()?;
    if chars.next().is_some() {
        return None; // unknown multi-char key name
    }
    // With Shift held, prefer the produced character (Alt+Shift+a -> 'A', Ctrl+Shift+2 -> '@').
    if ks.modifiers.shift {
        if let Some(c) = ks.key_char.as_deref().and_then(|s| s.chars().next()) {
            return Some(Key::Char(c));
        }
        return Some(Key::Char(base.to_ascii_uppercase()));
    }
    Some(Key::Char(base))
}

/// Builds a full key event (with unshifted base key, text and layout key) for the kitty protocol.
///
/// gpui reports `key` as the ASCII-equivalent of the pressed key and `key_char` as what the
/// active layout would type. On a non-Latin layout (`ф` on a Russian keyboard) that gives us
/// both the layout key and the US-layout "base" key the protocol asks for.
pub fn key_event(ks: &Keystroke, kind: KeyKind) -> Option<KeyEvent> {
    let mut key = key_from(ks)?;
    let mut base = match key {
        Key::Char(_) => ks.key.chars().next().map(|c| c.to_lowercase().next().unwrap_or(c)),
        _ => None,
    };
    let mut base_layout = None;
    if let (Key::Char(_), Some(text)) = (key, ks.key_char.as_deref()) {
        let mut it = text.chars();
        if let (Some(c), None) = (it.next(), it.next()) {
            if !c.is_ascii() && c.is_alphabetic() {
                base_layout = ks.key.chars().next().filter(char::is_ascii);
                base = Some(c.to_lowercase().next().unwrap_or(c));
                key = Key::Char(c);
            }
        }
    }
    Some(KeyEvent { key, base, text: ks.key_char.clone(), base_layout, mods: mods(&ks.modifiers), kind })
}
