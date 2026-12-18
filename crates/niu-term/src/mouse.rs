//! Mouse reporting (X10 / UTF-8 / SGR 1006) encoder.

use alacritty_terminal::term::TermMode;

use crate::keys::Mods;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion with no button held.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// True when the application has asked for any kind of mouse reporting.
pub fn reporting_enabled(mode: TermMode) -> bool {
    mode.intersects(TermMode::MOUSE_MODE)
}

/// Encodes a mouse event for a 0-based cell position. Returns `None` if the current mode does
/// not want this event (or the coordinates cannot be represented).
pub fn encode_mouse(
    mode: TermMode,
    button: MouseButton,
    action: MouseAction,
    col: usize,
    row: usize,
    mods: Mods,
) -> Option<Vec<u8>> {
    if !reporting_enabled(mode) {
        return None;
    }
    let is_wheel = matches!(button, MouseButton::WheelUp | MouseButton::WheelDown);
    match action {
        MouseAction::Motion => {
            // Motion needs 1002 (button held) or 1003 (any motion).
            let held = !matches!(button, MouseButton::None) && !is_wheel;
            let ok = if held {
                mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
            } else {
                mode.contains(TermMode::MOUSE_MOTION)
            };
            if !ok || is_wheel {
                return None;
            }
        }
        MouseAction::Release if is_wheel => return None,
        _ => {}
    }

    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let base: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    let mut code = base;
    if mods.shift {
        code += 4;
    }
    if mods.alt {
        code += 8;
    }
    if mods.ctrl {
        code += 16;
    }
    if action == MouseAction::Motion {
        code += 32;
    }

    let (x, y) = (col + 1, row + 1);
    if sgr {
        let suffix = if action == MouseAction::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{x};{y}{suffix}").into_bytes());
    }

    // Legacy encodings cannot name the released button.
    if action == MouseAction::Release {
        code = 3 + (code - base) ;
    }
    let mut out = b"\x1b[M".to_vec();
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    for v in [code as usize, x, y] {
        let val = v + 32;
        if utf8 {
            if val > 2047 {
                return None;
            }
            let ch = char::from_u32(val as u32)?;
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        } else {
            if val > 255 {
                return None;
            }
            out.push(val as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: Mods = Mods::NONE;
    fn click() -> TermMode {
        TermMode::MOUSE_REPORT_CLICK
    }

    #[test]
    fn disabled_without_mode() {
        assert_eq!(encode_mouse(TermMode::NONE, MouseButton::Left, MouseAction::Press, 0, 0, N), None);
    }

    #[test]
    fn sgr_press_release() {
        let m = click() | TermMode::SGR_MOUSE;
        assert_eq!(encode_mouse(m, MouseButton::Left, MouseAction::Press, 4, 9, N), Some(b"\x1b[<0;5;10M".to_vec()));
        assert_eq!(encode_mouse(m, MouseButton::Left, MouseAction::Release, 4, 9, N), Some(b"\x1b[<0;5;10m".to_vec()));
        assert_eq!(encode_mouse(m, MouseButton::Right, MouseAction::Press, 0, 0, Mods { ctrl: true, ..N }), Some(b"\x1b[<18;1;1M".to_vec()));
    }

    #[test]
    fn sgr_wheel() {
        let m = click() | TermMode::SGR_MOUSE;
        assert_eq!(encode_mouse(m, MouseButton::WheelUp, MouseAction::Press, 1, 2, N), Some(b"\x1b[<64;2;3M".to_vec()));
        assert_eq!(encode_mouse(m, MouseButton::WheelDown, MouseAction::Release, 1, 2, N), None);
    }

    #[test]
    fn legacy_encoding_and_limits() {
        assert_eq!(encode_mouse(click(), MouseButton::Left, MouseAction::Press, 0, 0, N), Some(vec![0x1b, b'[', b'M', 32, 33, 33]));
        assert_eq!(encode_mouse(click(), MouseButton::Left, MouseAction::Release, 0, 0, N), Some(vec![0x1b, b'[', b'M', 35, 33, 33]));
        assert_eq!(encode_mouse(click(), MouseButton::Left, MouseAction::Press, 300, 0, N), None);
        let utf8 = click() | TermMode::UTF8_MOUSE;
        assert!(encode_mouse(utf8, MouseButton::Left, MouseAction::Press, 300, 0, N).is_some());
    }

    #[test]
    fn motion_requires_drag_or_motion_mode() {
        let sgr = TermMode::SGR_MOUSE;
        assert_eq!(encode_mouse(click() | sgr, MouseButton::Left, MouseAction::Motion, 0, 0, N), None);
        assert_eq!(
            encode_mouse(TermMode::MOUSE_DRAG | sgr, MouseButton::Left, MouseAction::Motion, 0, 0, N),
            Some(b"\x1b[<32;1;1M".to_vec())
        );
        // hover without a button only in 1003
        assert_eq!(encode_mouse(TermMode::MOUSE_DRAG | sgr, MouseButton::None, MouseAction::Motion, 0, 0, N), None);
        assert_eq!(
            encode_mouse(TermMode::MOUSE_MOTION | sgr, MouseButton::None, MouseAction::Motion, 0, 0, N),
            Some(b"\x1b[<35;1;1M".to_vec())
        );
    }
}
