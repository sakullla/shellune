//! Mouse reporting: the bytes a program asked to receive for the pointer.
//!
//! A program turns reporting on with DECSET 1000 (presses and releases), 1002
//! (also motion while a button is held) or 1003 (all motion), and picks the
//! encoding with 1006 (SGR, unbounded coordinates) or 1005 (UTF-8). Without 1006
//! the classic X10 form is used, which cannot name a column or row past 223.
//!
//! Separately, a full-screen program that did not ask for the mouse still scrolls
//! with the wheel when the alternate-scroll mode (1007, on by default) is set: the
//! wheel becomes cursor-up and cursor-down, which is how `less` and `man` scroll.

use alacritty_terminal::term::TermMode;

/// Which button an event is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// Motion with no button held.
    None,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    /// Motion; with a button held, a drag.
    Motion,
}

/// The modifier keys held during a mouse event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

/// Whether the program asked for mouse events at all.
#[must_use]
pub fn mouse_reporting(mode: TermMode) -> bool {
    mode.intersects(TermMode::MOUSE_MODE)
}

/// The bytes to send for a mouse event, or `None` when the program did not ask
/// for this kind of event or the position cannot be encoded.
///
/// `row` and `column` are zero-based cells of the visible grid.
#[must_use]
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    row: usize,
    column: usize,
    modifiers: MouseModifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mouse_reporting(mode) {
        return None;
    }
    let wheel = matches!(
        button,
        MouseButton::WheelUp
            | MouseButton::WheelDown
            | MouseButton::WheelLeft
            | MouseButton::WheelRight
    );
    match action {
        // The wheel only presses.
        MouseAction::Release if wheel => return None,
        MouseAction::Motion => {
            let reported = if button == MouseButton::None {
                mode.contains(TermMode::MOUSE_MOTION)
            } else {
                mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG)
            };
            if !reported || wheel {
                return None;
            }
        }
        _ => {}
    }

    let mut code: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::WheelLeft => 66,
        MouseButton::WheelRight => 67,
    };
    if action == MouseAction::Motion {
        code += 32;
    }
    if modifiers.shift {
        code += 4;
    }
    if modifiers.alt {
        code += 8;
    }
    if modifiers.control {
        code += 16;
    }
    let column = column + 1;
    let row = row + 1;

    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{column};{row}{end}").into_bytes());
    }

    // X10: a release does not say which button, and every value is offset by 32.
    if action == MouseAction::Release {
        code = (code & !0b11) | 3;
    }
    let mut bytes = b"\x1b[M".to_vec();
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    for value in [code, column as u32, row as u32] {
        let value = value + 32;
        if value < 0x80 {
            bytes.push(value as u8);
        } else if utf8 {
            let character = char::from_u32(value).filter(|_| value <= 0x7ff)?;
            let mut buffer = [0; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        } else if value <= 0xff {
            bytes.push(value as u8);
        } else {
            return None;
        }
    }
    Some(bytes)
}

/// The keys the wheel sends to a full-screen program that did not ask for the
/// mouse, or `None` when the wheel should scroll the terminal's own history.
///
/// `lines` is positive for scrolling up.
#[must_use]
pub fn encode_alternate_scroll(lines: i32, mode: TermMode) -> Option<Vec<u8>> {
    if lines == 0
        || !mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        || mouse_reporting(mode)
    {
        return None;
    }
    let application = mode.contains(TermMode::APP_CURSOR);
    let key: &[u8] = match (lines > 0, application) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1b[A",
        (false, true) => b"\x1bOB",
        (false, false) => b"\x1b[B",
    };
    Some(key.repeat(lines.unsigned_abs() as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_events_are_reported_only_as_the_program_asked() {
        use MouseAction::{Motion, Press, Release};
        use MouseButton::{Left, None as NoButton, Right, WheelDown, WheelLeft, WheelUp};
        let click = TermMode::MOUSE_REPORT_CLICK;
        let sgr = TermMode::SGR_MOUSE;
        let (drag, motion) = (TermMode::MOUSE_DRAG | sgr, TermMode::MOUSE_MOTION | sgr);
        // Every event is at row 4, column 9 unless the case is about a far cell.
        type Case<'a> = (MouseButton, MouseAction, usize, TermMode, Option<&'a [u8]>);
        let cases: [Case; 14] = [
            (Left, Press, 9, TermMode::empty(), None),
            (WheelUp, Press, 9, sgr, None),
            (Left, Press, 9, click | sgr, Some(b"\x1b[<0;10;5M")),
            (Right, Release, 9, click | sgr, Some(b"\x1b[<2;10;5m")),
            (WheelDown, Press, 9, click | sgr, Some(b"\x1b[<65;10;5M")),
            (WheelLeft, Release, 9, click | sgr, None),
            (Left, Motion, 9, click | sgr, None),
            (Left, Motion, 9, drag, Some(b"\x1b[<32;10;5M")),
            (NoButton, Motion, 9, drag, None),
            (NoButton, Motion, 9, motion, Some(b"\x1b[<35;10;5M")),
            (Left, Press, 9, click, Some(b"\x1b[M *%")),
            (Left, Release, 9, click, Some(b"\x1b[M#*%")),
            // X10 has one byte per coordinate; UTF-8 coordinates reach further.
            (Left, Press, 300, click, None),
            (
                Left,
                Press,
                300,
                click | TermMode::UTF8_MOUSE,
                Some(b"\x1b[M \xc5\x8d%"),
            ),
        ];
        let mut wrong = Vec::new();
        for (button, action, column, mode, expected) in cases {
            let sent = encode_mouse(button, action, 4, column, MouseModifiers::default(), mode);
            if sent.as_deref() != expected {
                wrong.push(format!(
                    "{button:?} {action:?} {column} {mode:?} -> {sent:?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
