//! Keyboard → terminal byte encoding (xterm-compatible, legacy mode).
//!
//! Pure and framework-agnostic: the UI maps its own key events onto [`Key`]/[`Mods`].
//! Printable text without Ctrl/Alt should normally be sent as typed text (IME-friendly);
//! [`encode_key`] handles everything else and Ctrl/Alt chords.

use alacritty_terminal::term::TermMode;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Windows / Super / Cmd key. Never encoded; reserved for app shortcuts.
    pub logo: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { shift: false, ctrl: false, alt: false, logo: false };

    /// xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4). `1` means "no modifiers".
    pub fn xterm_param(self) -> u8 {
        1 + self.shift as u8 + (self.alt as u8) * 2 + (self.ctrl as u8) * 4
    }
    pub fn any_encoded(self) -> bool {
        self.shift || self.ctrl || self.alt
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedKey {
    Enter,
    Tab,
    Backspace,
    Escape,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1..=F20
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Named(NamedKey),
}

#[derive(Debug, Clone, Copy)]
pub struct KeyOptions {
    pub alt_sends_escape: bool,
}

impl Default for KeyOptions {
    fn default() -> Self {
        Self { alt_sends_escape: true }
    }
}

/// Encodes a key press. Returns `None` when the key produces no terminal input
/// (for example a plain printable key — send the typed text instead — or a logo-key chord).
pub fn encode_key(key: Key, mods: Mods, mode: TermMode, opts: KeyOptions) -> Option<Vec<u8>> {
    if mods.logo {
        return None;
    }
    match key {
        Key::Char(c) => encode_char(c, mods, opts),
        Key::Named(n) => encode_named(n, mods, mode, opts),
    }
}

fn with_alt(mut bytes: Vec<u8>, mods: Mods, opts: KeyOptions) -> Vec<u8> {
    if mods.alt && opts.alt_sends_escape {
        bytes.insert(0, 0x1b);
    }
    bytes
}

fn encode_char(c: char, mods: Mods, opts: KeyOptions) -> Option<Vec<u8>> {
    if mods.ctrl {
        let byte = match c {
            'a'..='z' => Some(c as u8 - b'a' + 1),
            'A'..='Z' => Some(c as u8 - b'A' + 1),
            '@' | ' ' | '2' => Some(0x00),
            '[' | '3' => Some(0x1b),
            '\\' | '4' => Some(0x1c),
            ']' | '5' => Some(0x1d),
            '^' | '~' | '6' => Some(0x1e),
            '_' | '/' | '7' | '-' => Some(0x1f),
            '?' | '8' => Some(0x7f),
            _ => None,
        };
        return byte.map(|b| with_alt(vec![b], mods, opts));
    }
    if mods.alt {
        if !opts.alt_sends_escape {
            return None;
        }
        let mut buf = [0u8; 4];
        return Some(with_alt(c.encode_utf8(&mut buf).as_bytes().to_vec(), mods, opts));
    }
    None
}

fn csi_with_mods(final_byte: u8, mods: Mods) -> Vec<u8> {
    // ESC [ 1 ; <m> <final>
    format!("\x1b[1;{}{}", mods.xterm_param(), final_byte as char).into_bytes()
}

fn tilde(code: u8, mods: Mods) -> Vec<u8> {
    if mods.any_encoded() {
        format!("\x1b[{};{}~", code, mods.xterm_param()).into_bytes()
    } else {
        format!("\x1b[{}~", code).into_bytes()
    }
}

fn encode_named(k: NamedKey, mods: Mods, mode: TermMode, opts: KeyOptions) -> Option<Vec<u8>> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let cursor_key = |final_byte: u8| -> Vec<u8> {
        if mods.any_encoded() {
            csi_with_mods(final_byte, mods)
        } else if app_cursor {
            vec![0x1b, b'O', final_byte]
        } else {
            vec![0x1b, b'[', final_byte]
        }
    };
    let out = match k {
        NamedKey::Enter => with_alt(vec![b'\r'], mods, opts),
        NamedKey::Tab => {
            if mods.shift {
                b"\x1b[Z".to_vec()
            } else {
                with_alt(vec![b'\t'], mods, opts)
            }
        }
        NamedKey::Backspace => {
            let b = if mods.ctrl { 0x08 } else { 0x7f };
            with_alt(vec![b], mods, opts)
        }
        NamedKey::Escape => with_alt(vec![0x1b], mods, opts),
        NamedKey::Space => {
            if mods.ctrl {
                with_alt(vec![0x00], mods, opts)
            } else if mods.alt && opts.alt_sends_escape {
                vec![0x1b, b' ']
            } else {
                return None; // plain space is text input
            }
        }
        NamedKey::Up => cursor_key(b'A'),
        NamedKey::Down => cursor_key(b'B'),
        NamedKey::Right => cursor_key(b'C'),
        NamedKey::Left => cursor_key(b'D'),
        NamedKey::Home => cursor_key(b'H'),
        NamedKey::End => cursor_key(b'F'),
        NamedKey::Insert => tilde(2, mods),
        NamedKey::Delete => tilde(3, mods),
        NamedKey::PageUp => tilde(5, mods),
        NamedKey::PageDown => tilde(6, mods),
        NamedKey::F(n) => match n {
            1..=4 => {
                let f = b'P' + (n - 1);
                if mods.any_encoded() {
                    csi_with_mods(f, mods)
                } else {
                    vec![0x1b, b'O', f]
                }
            }
            5..=20 => {
                let code = match n {
                    5 => 15,
                    6 => 17,
                    7 => 18,
                    8 => 19,
                    9 => 20,
                    10 => 21,
                    11 => 23,
                    12 => 24,
                    13 => 25,
                    14 => 26,
                    15 => 28,
                    16 => 29,
                    17 => 31,
                    18 => 32,
                    19 => 33,
                    _ => 34,
                };
                tilde(code, mods)
            }
            _ => return None,
        },
    };
    Some(out)
}

// ===== kitty keyboard protocol ==========================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyKind {
    #[default]
    Press,
    Repeat,
    Release,
}

/// A full key event, as needed by the kitty keyboard protocol.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    /// Unshifted key (`a` for Shift+A). Defaults to the lowercase of `key`.
    pub base: Option<char>,
    /// Text the key would insert, if any.
    pub text: Option<String>,
    /// The same key on a standard US layout (`a` for `ф` on a Russian layout), when it differs.
    pub base_layout: Option<char>,
    pub mods: Mods,
    pub kind: KeyKind,
}

impl KeyEvent {
    pub fn press(key: Key, mods: Mods) -> Self {
        Self { key, base: None, text: None, base_layout: None, mods, kind: KeyKind::Press }
    }
}

/// True when the program enabled any kitty keyboard enhancement flag.
pub fn kitty_active(mode: TermMode) -> bool {
    mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL)
}

/// Encodes a key event honoring the kitty keyboard protocol when the program enabled it,
/// otherwise falls back to [`encode_key`] (press/repeat only; releases are never sent).
pub fn encode_key_event(ev: &KeyEvent, mode: TermMode, opts: KeyOptions) -> Option<Vec<u8>> {
    if !kitty_active(mode) {
        return match ev.kind {
            KeyKind::Release => None,
            _ => encode_key(ev.key, ev.mods, mode, opts),
        };
    }
    encode_kitty(ev, mode)
}

enum Kind {
    /// `CSI code u`
    U(u32),
    /// `CSI 1 ; mods final`
    Final(u8),
    /// `CSI code ; mods ~`
    Tilde(u8),
}

fn encode_kitty(ev: &KeyEvent, mode: TermMode) -> Option<Vec<u8>> {
    let disambiguate = mode.contains(TermMode::DISAMBIGUATE_ESC_CODES);
    let want_events = mode.contains(TermMode::REPORT_EVENT_TYPES);
    let want_alts = mode.contains(TermMode::REPORT_ALTERNATE_KEYS);
    let all_keys = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let want_text = mode.contains(TermMode::REPORT_ASSOCIATED_TEXT);

    let kind = match (ev.kind, want_events) {
        (KeyKind::Release, false) => return None,
        (KeyKind::Repeat, false) => KeyKind::Press,
        (k, _) => k,
    };
    let event_code = match kind {
        KeyKind::Press => 1,
        KeyKind::Repeat => 2,
        KeyKind::Release => 3,
    };

    let m = ev.mods;
    let mod_bits = m.shift as u32 | (m.alt as u32) << 1 | (m.ctrl as u32) << 2 | (m.logo as u32) << 3;
    let mod_field = 1 + mod_bits;
    let only_shift_or_none = !m.alt && !m.ctrl && !m.logo;

    let (class, is_text_key, legacy_plain): (Kind, bool, Option<Vec<u8>>) = match ev.key {
        Key::Char(c) => {
            let base = ev.base.unwrap_or_else(|| c.to_lowercase().next().unwrap_or(c));
            (Kind::U(base as u32), true, None)
        }
        Key::Named(n) => match n {
            NamedKey::Escape => (Kind::U(27), false, None),
            NamedKey::Enter => (Kind::U(13), false, Some(vec![b'\r'])),
            NamedKey::Tab => (Kind::U(9), false, Some(vec![b'\t'])),
            NamedKey::Backspace => (Kind::U(127), false, Some(vec![0x7f])),
            NamedKey::Space => (Kind::U(32), true, None),
            NamedKey::Up => (Kind::Final(b'A'), false, None),
            NamedKey::Down => (Kind::Final(b'B'), false, None),
            NamedKey::Right => (Kind::Final(b'C'), false, None),
            NamedKey::Left => (Kind::Final(b'D'), false, None),
            NamedKey::Home => (Kind::Final(b'H'), false, None),
            NamedKey::End => (Kind::Final(b'F'), false, None),
            NamedKey::Insert => (Kind::Tilde(2), false, None),
            NamedKey::Delete => (Kind::Tilde(3), false, None),
            NamedKey::PageUp => (Kind::Tilde(5), false, None),
            NamedKey::PageDown => (Kind::Tilde(6), false, None),
            NamedKey::F(n) => match n {
                1..=4 => (Kind::Final(b'P' + (n - 1)), false, None),
                5..=12 => {
                    let code = [15, 17, 18, 19, 20, 21, 23, 24][(n - 5) as usize];
                    (Kind::Tilde(code), false, None)
                }
                13..=20 => (Kind::U(57376 + (n as u32 - 13)), false, None),
                _ => return None,
            },
        },
    };

    // Plain (unmodified) presses that the protocol leaves in their legacy form.
    let is_press = kind == KeyKind::Press;
    let unmodified = mod_field == 1;
    if is_press && unmodified {
        match &class {
            // Functional keys keep their legacy form when unmodified, even in "all keys" mode.
            Kind::Final(_) | Kind::Tilde(_) => {
                return encode_key(ev.key, m, mode, KeyOptions::default());
            }
            Kind::U(_) if !all_keys => {
                if let Some(bytes) = legacy_plain {
                    return Some(bytes);
                }
            }
            Kind::U(_) => {}
        }
    }

    // Text keys: only shift (or nothing) held → plain text unless "all keys as escape codes".
    if is_text_key && only_shift_or_none && !all_keys {
        if kind == KeyKind::Release {
            return None; // releases of text keys are only reported in "all keys" mode
        }
        return None;
    }
    // Without any disambiguation flags set, modified text keys use legacy encodings.
    if !disambiguate && !all_keys {
        return encode_key(ev.key, m, mode, KeyOptions::default());
    }

    let mut out = String::from("\x1b[");
    let mods_part = if event_code != 1 {
        format!("{mod_field}:{event_code}")
    } else if mod_field != 1 {
        mod_field.to_string()
    } else {
        String::new()
    };
    match class {
        Kind::U(code) => {
            out.push_str(&code.to_string());
            if want_alts {
                if let Key::Char(c) = ev.key {
                    let base = ev.base.unwrap_or_else(|| c.to_lowercase().next().unwrap_or(c));
                    let shifted = (m.shift && c != base).then_some(c as u32);
                    let layout = ev.base_layout.filter(|b| *b != base).map(|b| b as u32);
                    match (shifted, layout) {
                        (Some(sh), Some(bl)) => out.push_str(&format!(":{sh}:{bl}")),
                        (Some(sh), None) => out.push_str(&format!(":{sh}")),
                        (None, Some(bl)) => out.push_str(&format!("::{bl}")),
                        (None, None) => {}
                    }
                }
            }
            let text = if want_text && all_keys && kind != KeyKind::Release && !m.ctrl && !m.alt && !m.logo {
                ev.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
            } else {
                None
            };
            if let Some(t) = text {
                let cps: Vec<String> = t.chars().map(|c| (c as u32).to_string()).collect();
                out.push_str(&format!(";{mods_part};{}", cps.join(":")));
            } else if !mods_part.is_empty() {
                out.push_str(&format!(";{mods_part}"));
            }
            out.push('u');
        }
        Kind::Final(f) => {
            out.push_str("1");
            out.push_str(&format!(";{}", if mods_part.is_empty() { "1".to_string() } else { mods_part }));
            out.push(f as char);
        }
        Kind::Tilde(code) => {
            out.push_str(&code.to_string());
            if !mods_part.is_empty() {
                out.push_str(&format!(";{mods_part}"));
            }
            out.push('~');
        }
    }
    Some(out.into_bytes())
}

/// Modifier keys themselves (reported by the kitty protocol in "all keys" mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKey {
    Shift,
    Ctrl,
    Alt,
    Super,
}

impl ModKey {
    /// Code point the protocol assigns to the *left* variant of the key.
    pub fn code(self) -> u32 {
        match self {
            ModKey::Shift => 57441,
            ModKey::Ctrl => 57442,
            ModKey::Alt => 57443,
            ModKey::Super => 57444,
        }
    }
}

/// Events for modifier keys whose state changed from `prev` to `now`.
///
/// Only emitted when the program asked for "report all keys as escape codes"; releases also
/// need "report event types". Left/right variants cannot be told apart, so left is reported.
pub fn encode_modifier_changes(prev: Mods, now: Mods, mode: TermMode) -> Vec<u8> {
    let mut out = Vec::new();
    if !mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        return out;
    }
    let want_events = mode.contains(TermMode::REPORT_EVENT_TYPES);
    for (key, was, is) in [
        (ModKey::Shift, prev.shift, now.shift),
        (ModKey::Ctrl, prev.ctrl, now.ctrl),
        (ModKey::Alt, prev.alt, now.alt),
        (ModKey::Super, prev.logo, now.logo),
    ] {
        if was == is {
            continue;
        }
        if !is && !want_events {
            continue; // release not requested
        }
        let bits = now.shift as u32 | (now.alt as u32) << 1 | (now.ctrl as u32) << 2 | (now.logo as u32) << 3;
        let mods = 1 + bits;
        let event = if is { String::new() } else { ":3".to_string() };
        out.extend_from_slice(format!("\x1b[{};{}{}u", key.code(), mods, event).as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: Mods = Mods::NONE;
    const O: KeyOptions = KeyOptions { alt_sends_escape: true };
    fn enc(k: Key, m: Mods, mode: TermMode) -> Option<Vec<u8>> {
        encode_key(k, m, mode, O)
    }
    fn ctrl() -> Mods {
        Mods { ctrl: true, ..N }
    }
    fn alt() -> Mods {
        Mods { alt: true, ..N }
    }
    fn shift() -> Mods {
        Mods { shift: true, ..N }
    }

    #[test]
    fn ctrl_letters() {
        assert_eq!(enc(Key::Char('c'), ctrl(), TermMode::NONE), Some(vec![3]));
        assert_eq!(enc(Key::Char('A'), ctrl(), TermMode::NONE), Some(vec![1]));
        assert_eq!(enc(Key::Char('['), ctrl(), TermMode::NONE), Some(vec![0x1b]));
        assert_eq!(enc(Key::Char('/'), ctrl(), TermMode::NONE), Some(vec![0x1f]));
        assert_eq!(enc(Key::Named(NamedKey::Space), ctrl(), TermMode::NONE), Some(vec![0]));
    }

    #[test]
    fn plain_text_is_not_encoded() {
        assert_eq!(enc(Key::Char('a'), N, TermMode::NONE), None);
        assert_eq!(enc(Key::Char('A'), shift(), TermMode::NONE), None);
        assert_eq!(enc(Key::Named(NamedKey::Space), N, TermMode::NONE), None);
    }

    #[test]
    fn alt_prefix() {
        assert_eq!(enc(Key::Char('f'), alt(), TermMode::NONE), Some(b"\x1bf".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::Backspace), alt(), TermMode::NONE), Some(vec![0x1b, 0x7f]));
        let off = KeyOptions { alt_sends_escape: false };
        assert_eq!(encode_key(Key::Char('f'), alt(), TermMode::NONE, off), None);
    }

    #[test]
    fn arrows_respect_application_mode_and_modifiers() {
        assert_eq!(enc(Key::Named(NamedKey::Up), N, TermMode::NONE), Some(b"\x1b[A".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::Up), N, TermMode::APP_CURSOR), Some(b"\x1bOA".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::Left), ctrl(), TermMode::APP_CURSOR), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::Right), alt(), TermMode::NONE), Some(b"\x1b[1;3C".to_vec()));
        let cs = Mods { ctrl: true, shift: true, ..N };
        assert_eq!(enc(Key::Named(NamedKey::Home), cs, TermMode::NONE), Some(b"\x1b[1;6H".to_vec()));
    }

    #[test]
    fn editing_and_function_keys() {
        assert_eq!(enc(Key::Named(NamedKey::Delete), N, TermMode::NONE), Some(b"\x1b[3~".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::PageUp), ctrl(), TermMode::NONE), Some(b"\x1b[5;5~".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::F(1)), N, TermMode::NONE), Some(b"\x1bOP".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::F(4)), shift(), TermMode::NONE), Some(b"\x1b[1;2S".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::F(5)), N, TermMode::NONE), Some(b"\x1b[15~".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::F(12)), N, TermMode::NONE), Some(b"\x1b[24~".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::F(21)), N, TermMode::NONE), None);
    }

    #[test]
    fn misc_named() {
        assert_eq!(enc(Key::Named(NamedKey::Enter), N, TermMode::NONE), Some(vec![b'\r']));
        assert_eq!(enc(Key::Named(NamedKey::Tab), shift(), TermMode::NONE), Some(b"\x1b[Z".to_vec()));
        assert_eq!(enc(Key::Named(NamedKey::Backspace), N, TermMode::NONE), Some(vec![0x7f]));
        assert_eq!(enc(Key::Named(NamedKey::Backspace), ctrl(), TermMode::NONE), Some(vec![0x08]));
    }

    #[test]
    fn logo_chords_are_left_to_the_app() {
        let m = Mods { logo: true, ..N };
        assert_eq!(enc(Key::Char('c'), m, TermMode::NONE), None);
    }

    // ---- kitty ----
    fn kev(key: Key, mods: Mods, kind: KeyKind) -> KeyEvent {
        KeyEvent { key, base: None, text: None, base_layout: None, mods, kind }
    }
    fn k(flags: TermMode, ev: KeyEvent) -> Option<Vec<u8>> {
        encode_key_event(&ev, flags, KeyOptions::default())
    }
    const D: TermMode = TermMode::DISAMBIGUATE_ESC_CODES;

    #[test]
    fn kitty_off_falls_back_to_legacy_and_drops_releases() {
        let up = kev(Key::Named(NamedKey::Up), N, KeyKind::Press);
        assert_eq!(k(TermMode::NONE, up), Some(b"\x1b[A".to_vec()));
        let rel = kev(Key::Named(NamedKey::Up), N, KeyKind::Release);
        assert_eq!(k(TermMode::NONE, rel), None);
    }

    #[test]
    fn kitty_disambiguate() {
        let p = KeyKind::Press;
        assert_eq!(k(D, kev(Key::Named(NamedKey::Escape), N, p)), Some(b"\x1b[27u".to_vec()));
        assert_eq!(k(D, kev(Key::Char('a'), ctrl(), p)), Some(b"\x1b[97;5u".to_vec()));
        assert_eq!(k(D, kev(Key::Char('a'), alt(), p)), Some(b"\x1b[97;3u".to_vec()));
        assert_eq!(k(D, kev(Key::Char('a'), N, p)), None, "plain text stays text");
        assert_eq!(k(D, kev(Key::Char('A'), shift(), p)), None, "shifted text stays text");
        assert_eq!(k(D, kev(Key::Named(NamedKey::Enter), N, p)), Some(vec![b'\r']));
        assert_eq!(k(D, kev(Key::Named(NamedKey::Enter), ctrl(), p)), Some(b"\x1b[13;5u".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::Tab), shift(), p)), Some(b"\x1b[9;2u".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::Up), N, p)), Some(b"\x1b[A".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::Up), shift(), p)), Some(b"\x1b[1;2A".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::F(5)), ctrl(), p)), Some(b"\x1b[15;5~".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::F(13)), N, p)), Some(b"\x1b[57376u".to_vec()));
        assert_eq!(k(D, kev(Key::Named(NamedKey::Delete), N, p)), Some(b"\x1b[3~".to_vec()));
    }

    #[test]
    fn kitty_all_keys_text_and_events() {
        let all = D | TermMode::REPORT_ALL_KEYS_AS_ESC;
        let ev = TermMode::REPORT_EVENT_TYPES;
        let txt = TermMode::REPORT_ASSOCIATED_TEXT;
        let alt_keys = TermMode::REPORT_ALTERNATE_KEYS;
        assert_eq!(k(all, kev(Key::Char('a'), N, KeyKind::Press)), Some(b"\x1b[97u".to_vec()));
        assert_eq!(k(all, kev(Key::Named(NamedKey::Enter), N, KeyKind::Press)), Some(b"\x1b[13u".to_vec()));
        assert_eq!(k(all, kev(Key::Named(NamedKey::Up), N, KeyKind::Press)), Some(b"\x1b[A".to_vec()), "unmodified arrows stay legacy");
        assert_eq!(k(all, kev(Key::Named(NamedKey::Delete), N, KeyKind::Press)), Some(b"\x1b[3~".to_vec()));
        let mut with_text = kev(Key::Char('a'), N, KeyKind::Press);
        with_text.text = Some("a".into());
        assert_eq!(k(all | txt, with_text), Some(b"\x1b[97;;97u".to_vec()));
        assert_eq!(k(all | alt_keys, kev(Key::Char('A'), shift(), KeyKind::Press)), Some(b"\x1b[97:65;2u".to_vec()));
        // events
        assert_eq!(k(all | ev, kev(Key::Char('a'), N, KeyKind::Release)), Some(b"\x1b[97;1:3u".to_vec()));
        assert_eq!(k(all | ev, kev(Key::Char('a'), N, KeyKind::Repeat)), Some(b"\x1b[97;1:2u".to_vec()));
        assert_eq!(k(all, kev(Key::Char('a'), N, KeyKind::Release)), None, "needs the event-types flag");
        assert_eq!(k(D | ev, kev(Key::Named(NamedKey::Up), N, KeyKind::Release)), Some(b"\x1b[1;1:3A".to_vec()));
        assert_eq!(k(D | ev, kev(Key::Char('a'), N, KeyKind::Release)), None, "text-key release only in all-keys mode");
    }

    #[test]
    fn kitty_negotiation_through_the_emulator() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{Config as TC, Term};
        use alacritty_terminal::vte::ansi::Processor;
        let cfg = TC { kitty_keyboard: true, ..Default::default() };
        let mut term = Term::new(cfg, &crate::session::TermSize::new(10, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b[>1u");
        assert!(term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES));
        assert_eq!(
            encode_key_event(&kev(Key::Named(NamedKey::Escape), N, KeyKind::Press), *term.mode(), KeyOptions::default()),
            Some(b"\x1b[27u".to_vec())
        );
        parser.advance(&mut term, b"\x1b[<u");
        assert!(!term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES), "pop restores legacy mode");
    }

    #[test]
    fn kitty_base_layout_key() {
        let all = D | TermMode::REPORT_ALL_KEYS_AS_ESC | TermMode::REPORT_ALTERNATE_KEYS;
        // Russian layout: the key labelled ф sits where `a` is on a US keyboard.
        let mut ev = kev(Key::Char('ф'), N, KeyKind::Press);
        ev.base = Some('ф');
        ev.base_layout = Some('a');
        assert_eq!(k(all, ev.clone()), Some("\x1b[1092::97u".as_bytes().to_vec()));
        // shifted: Ф (1060) plus the base layout key
        let mut sh = kev(Key::Char('Ф'), shift(), KeyKind::Press);
        sh.base = Some('ф');
        sh.base_layout = Some('a');
        assert_eq!(k(all, sh), Some("\x1b[1092:1060:97;2u".as_bytes().to_vec()));
        // not reported without the alternate-keys flag
        let no_alts = D | TermMode::REPORT_ALL_KEYS_AS_ESC;
        assert_eq!(k(no_alts, ev), Some("\x1b[1092u".as_bytes().to_vec()));
        // identical layouts add nothing
        let mut same = kev(Key::Char('a'), N, KeyKind::Press);
        same.base_layout = Some('a');
        assert_eq!(k(all, same), Some(b"\x1b[97u".to_vec()));
    }

    #[test]
    fn kitty_modifier_only_events() {
        let all = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC;
        let ev = TermMode::REPORT_EVENT_TYPES;
        let none = Mods::NONE;
        // not requested -> nothing
        assert!(encode_modifier_changes(none, shift(), D).is_empty());
        // press shift, then ctrl on top of it
        assert_eq!(encode_modifier_changes(none, shift(), all), b"\x1b[57441;2u");
        let cs = Mods { ctrl: true, shift: true, ..N };
        assert_eq!(encode_modifier_changes(shift(), cs, all), b"\x1b[57442;6u");
        // release needs the event-types flag
        assert!(encode_modifier_changes(cs, shift(), all).is_empty());
        assert_eq!(encode_modifier_changes(cs, shift(), all | ev), b"\x1b[57442;2:3u");
        // several changes at once are reported in a stable order
        let out = encode_modifier_changes(none, cs, all);
        assert_eq!(out, b"\x1b[57441;6u\x1b[57442;6u");
    }
}
