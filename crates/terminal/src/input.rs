//! Encoding of keys and text into the bytes a terminal program reads (R8).
//!
//! A terminal is not a text field: most keys are not characters but escape
//! sequences, and which sequence is correct depends on modes the running program
//! switched on (application cursor keys, bracketed paste). The rules live here,
//! away from GPUI, so they can be checked against the sequences xterm defines
//! without opening a window.
//!
//! One decision is worth stating: a plain printable key returns `None` from
//! [`encode_key`]. The character itself arrives through the text-input path, which is
//! also the path an input method uses. Sending it here as well would type every
//! letter twice, and would put committed IME text in front of the composition.
//! Keys that the text-input path does not cover — arrows, function keys,
//! Control combinations, Escape, Enter — are encoded here.

use alacritty_terminal::term::TermMode;

/// Modifier keys held during a key press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub control: bool,
    /// Alt (Option on macOS).
    pub alt: bool,
    /// The platform key: Command on macOS, Windows/Super elsewhere.
    pub platform: bool,
}

impl KeyModifiers {
    /// No modifier held.
    pub const NONE: Self = Self {
        shift: false,
        control: false,
        alt: false,
        platform: false,
    };

    /// Control only.
    #[must_use]
    pub fn control() -> Self {
        Self {
            control: true,
            ..Self::NONE
        }
    }

    /// Shift only.
    #[must_use]
    pub fn shift() -> Self {
        Self {
            shift: true,
            ..Self::NONE
        }
    }

    /// Control and shift, the terminal's own clipboard shortcuts.
    #[must_use]
    pub fn control_shift() -> Self {
        Self {
            control: true,
            shift: true,
            ..Self::NONE
        }
    }

    /// Whether the platform key is held, which the shell must never see.
    #[must_use]
    pub fn has_platform(self) -> bool {
        self.platform
    }

    /// The xterm modifier parameter: 1 plus the modifier bits.
    fn parameter(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.control)
            + 8 * u8::from(self.platform)
    }

    /// The prefix a modifier adds in front of a byte, for the control table.
    fn escape_prefix(self) -> Vec<u8> {
        if self.alt || self.platform {
            vec![0x1b]
        } else {
            Vec::new()
        }
    }
}

/// A key the encoder understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable character key.
    Character(char),
    /// Return.
    Enter,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Escape.
    Escape,
    /// Space, which is only encoded when a modifier makes it a control code.
    Space,
    /// Delete (forward).
    Delete,
    /// Insert.
    Insert,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Function key, 1 to 12.
    Function(u8),
}

impl Key {
    /// The key a platform keystroke name describes, if this module handles it.
    ///
    /// Names follow the GPUI/keymap spelling, so a view can pass the keystroke
    /// through without its own table.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let single = {
            let mut characters = name.chars();
            match (characters.next(), characters.next()) {
                (Some(character), None) => Some(character),
                _ => None,
            }
        };
        match name {
            "enter" => Some(Self::Enter),
            "tab" => Some(Self::Tab),
            "backspace" => Some(Self::Backspace),
            "escape" => Some(Self::Escape),
            "space" => Some(Self::Space),
            "delete" => Some(Self::Delete),
            "insert" => Some(Self::Insert),
            "home" => Some(Self::Home),
            "end" => Some(Self::End),
            "pageup" | "page_up" => Some(Self::PageUp),
            "pagedown" | "page_down" => Some(Self::PageDown),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => {
                if let Some(rest) = name.strip_prefix('f')
                    && let Ok(number) = rest.parse::<u8>()
                    && (1..=12).contains(&number)
                {
                    return Some(Self::Function(number));
                }
                single.map(Self::Character)
            }
        }
    }
}

/// The bytes a key press sends.
///
/// `None` means the key produces no bytes here: a plain printable character, a
/// combination reserved for a shell shortcut, or a key the terminal does not map.
#[must_use]
pub fn encode_key(key: Key, modifiers: KeyModifiers, mode: TermMode) -> Option<Vec<u8>> {
    match key {
        Key::Character(character) => encode_character(character, modifiers),
        Key::Space => {
            if modifiers.control {
                Some(vec![0x00])
            } else {
                None
            }
        }
        Key::Enter => Some(with_prefix(b"\r".to_vec(), modifiers)),
        Key::Tab => {
            if modifiers.shift {
                Some(b"\x1b[Z".to_vec())
            } else if modifiers.alt {
                Some(b"\x1b\t".to_vec())
            } else {
                Some(b"\t".to_vec())
            }
        }
        Key::Backspace => Some(with_prefix(
            vec![if modifiers.control { 0x08 } else { 0x7f }],
            modifiers,
        )),
        Key::Escape => Some(vec![0x1b]),
        Key::Up => Some(cursor_key(b'A', modifiers, mode)),
        Key::Down => Some(cursor_key(b'B', modifiers, mode)),
        Key::Right => Some(cursor_key(b'C', modifiers, mode)),
        Key::Left => Some(cursor_key(b'D', modifiers, mode)),
        Key::Home => Some(home_end(b'H', modifiers, mode)),
        Key::End => Some(home_end(b'F', modifiers, mode)),
        Key::Insert => Some(tilde_key(2, modifiers)),
        Key::Delete => Some(tilde_key(3, modifiers)),
        Key::PageUp => Some(tilde_key(5, modifiers)),
        Key::PageDown => Some(tilde_key(6, modifiers)),
        Key::Function(number) => function_key(number, modifiers),
    }
}

/// Text typed through the text-input path, with line breaks the terminal expects.
///
/// A shell treats `\r` as the Return key and a bare `\n` as a literal control
/// character, so multi-line text is normalised before it is sent.
#[must_use]
pub fn encode_text(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                // A CRLF pair is one Return; a lone CR stays as it is.
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                bytes.push(b'\r');
            }
            '\n' => bytes.push(b'\r'),
            character => {
                let mut buffer = [0u8; 4];
                bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    bytes
}

/// Whether a paste must be confirmed before any byte is written.
///
/// More than one line, a trailing line break, or a control character other than
/// tab can execute or inject input the user did not mean as a single keystroke.
/// A single line of ordinary text does not need a confirmation.
#[must_use]
pub fn paste_needs_confirmation(text: &str) -> bool {
    if text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return true;
    }
    text.chars().any(|character| {
        let code = u32::from(character);
        (code < 0x20 && character != '\t') || code == 0x7f || (0x80..0xa0).contains(&code)
    })
}

/// A short view of a paste: the first lines, and how many lines there are.
///
/// The count treats a final empty piece from a trailing break as its own line,
/// because that break is what would submit the paste.
#[must_use]
pub fn paste_preview(text: &str, max_lines: usize) -> (usize, String) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let count = lines.len();
    let mut shown = lines
        .iter()
        .take(max_lines.max(1))
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if count > max_lines {
        shown.push('\n');
        shown.push('…');
    }
    (count, shown)
}

/// Pasted text, wrapped when the running program asked for bracketed paste.
///
/// Bracketed paste is what stops an editor from treating a paste as typing: without
/// the markers, Vim starts inserting at every line, and a shell with auto-indent
/// mangles pasted code.
#[must_use]
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    let body = encode_text(text);
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        body
    }
}

fn encode_character(character: char, modifiers: KeyModifiers) -> Option<Vec<u8>> {
    if modifiers.control {
        let control = control_code(character)?;
        let mut bytes = modifiers.escape_prefix();
        bytes.push(control);
        return Some(bytes);
    }
    if modifiers.alt || modifiers.platform {
        if modifiers.platform {
            return None;
        }
        let mut bytes = vec![0x1b];
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        return Some(bytes);
    }
    // Plain text arrives through the text-input path.
    None
}

/// The C0 code a Control combination produces.
fn control_code(character: char) -> Option<u8> {
    let upper = character.to_ascii_uppercase();
    match upper {
        'A'..='Z' => Some(upper as u8 - b'A' + 1),
        ' ' | '@' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

fn with_prefix(mut bytes: Vec<u8>, modifiers: KeyModifiers) -> Vec<u8> {
    if modifiers.alt || modifiers.platform {
        let mut prefixed = vec![0x1b];
        prefixed.append(&mut bytes);
        return prefixed;
    }
    bytes
}

fn cursor_key(final_byte: u8, modifiers: KeyModifiers, mode: TermMode) -> Vec<u8> {
    if modifiers.parameter() > 1 {
        let mut bytes = format!("\x1b[1;{}", modifiers.parameter()).into_bytes();
        bytes.push(final_byte);
        return bytes;
    }
    if mode.contains(TermMode::APP_CURSOR) {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn home_end(final_byte: u8, modifiers: KeyModifiers, mode: TermMode) -> Vec<u8> {
    if modifiers.parameter() > 1 {
        return format!("\x1b[1;{}{}", modifiers.parameter(), final_byte as char).into_bytes();
    }
    if mode.contains(TermMode::APP_CURSOR) {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn tilde_key(code: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if modifiers.parameter() > 1 {
        format!("\x1b[{};{}~", code, modifiers.parameter()).into_bytes()
    } else {
        format!("\x1b[{}~", code).into_bytes()
    }
}

fn function_key(number: u8, modifiers: KeyModifiers) -> Option<Vec<u8>> {
    let modifier = modifiers.parameter();
    let code = match number {
        // The first four function keys use the SS3 form when unmodified.
        1..=4 => {
            let final_byte = b'P' + (number - 1);
            return Some(if modifier > 1 {
                let mut bytes = format!("\x1b[1;{}", modifier).into_bytes();
                bytes.push(final_byte);
                bytes
            } else {
                vec![0x1b, b'O', final_byte]
            });
        }
        5 => 15,
        6 => 17,
        7 => 18,
        8 => 19,
        9 => 20,
        10 => 21,
        11 => 23,
        12 => 24,
        _ => return None,
    };
    Some(tilde_key(code, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_is_wrapped_only_when_the_program_asked_for_it() {
        assert_eq!(encode_paste("ls\n", TermMode::empty()), b"ls\r");
        assert!(paste_needs_confirmation("ls\n"));
        assert!(paste_needs_confirmation("two\r\nlines"));
        assert!(paste_needs_confirmation("has\u{001b}esc"));
        assert!(!paste_needs_confirmation("echo hello"));
        assert!(!paste_needs_confirmation("a\tb"));
        let (count, preview) = paste_preview("one\r\ntwo\r\nthree", 2);
        assert_eq!(count, 3);
        assert!(preview.starts_with("one\ntwo"));
        assert_eq!(
            encode_paste("ls\n", TermMode::BRACKETED_PASTE),
            b"\x1b[200~ls\r\x1b[201~"
        );
    }

    #[test]
    fn keys_encode_the_way_xterm_sends_them() {
        const NONE: KeyModifiers = KeyModifiers::NONE;
        let (ctrl, shift) = (KeyModifiers::control(), KeyModifiers::shift());
        let alt = KeyModifiers { alt: true, ..NONE };
        let platform = KeyModifiers {
            platform: true,
            ..NONE
        };
        let normal = TermMode::empty();
        let cases: [(Key, KeyModifiers, TermMode, Option<&[u8]>); 29] = [
            (Key::Character('c'), ctrl, normal, Some(b"\x03")),
            (Key::Character('C'), ctrl, normal, Some(b"\x03")),
            (Key::Character('z'), ctrl, normal, Some(b"\x1a")),
            (Key::Character('['), ctrl, normal, Some(b"\x1b")),
            (Key::Character('_'), ctrl, normal, Some(b"\x1f")),
            (Key::Character('?'), ctrl, normal, Some(b"\x7f")),
            (Key::Space, ctrl, normal, Some(b"\x00")),
            (Key::Character('b'), alt, normal, Some(b"\x1bb")),
            (Key::Enter, alt, normal, Some(b"\x1b\r")),
            // Plain text goes through the text input path, and Cmd is the window's.
            (Key::Character('a'), NONE, normal, None),
            (Key::Character('中'), NONE, normal, None),
            (Key::Character('k'), platform, normal, None),
            (Key::Up, NONE, normal, Some(b"\x1b[A")),
            (Key::Up, NONE, TermMode::APP_CURSOR, Some(b"\x1bOA")),
            (Key::Up, shift, TermMode::APP_CURSOR, Some(b"\x1b[1;2A")),
            (
                Key::Left,
                KeyModifiers::control_shift(),
                normal,
                Some(b"\x1b[1;6D"),
            ),
            (Key::Home, NONE, normal, Some(b"\x1b[H")),
            (Key::Home, NONE, TermMode::APP_CURSOR, Some(b"\x1bOH")),
            (Key::Delete, NONE, normal, Some(b"\x1b[3~")),
            (Key::PageUp, ctrl, normal, Some(b"\x1b[5;5~")),
            (Key::Function(1), NONE, normal, Some(b"\x1bOP")),
            (Key::Function(1), shift, normal, Some(b"\x1b[1;2P")),
            (Key::Function(12), NONE, normal, Some(b"\x1b[24~")),
            (Key::Function(13), NONE, normal, None),
            (Key::Enter, NONE, normal, Some(b"\r")),
            (Key::Tab, shift, normal, Some(b"\x1b[Z")),
            (Key::Escape, NONE, normal, Some(b"\x1b")),
            (Key::Backspace, NONE, normal, Some(b"\x7f")),
            (Key::Backspace, ctrl, normal, Some(b"\x08")),
        ];
        let mut wrong = Vec::new();
        for (key, modifiers, mode, expected) in cases {
            let sent = encode_key(key, modifiers, mode);
            if sent.as_deref() != expected {
                wrong.push(format!("{key:?} {modifiers:?} {mode:?} -> {sent:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
