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

use crate::charset::{TerminalCharset, encode_charset_text};

/// Which byte Backspace sends to the session (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackspaceMode {
    /// DEL (`0x7f`), the default every session had before the choice existed.
    #[default]
    Del,
    /// BS (`0x08`).
    Bs,
}

impl BackspaceMode {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::Del, Self::Bs];

    /// The stored name.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Del => "del",
            Self::Bs => "bs",
        }
    }

    /// Parses a stored or typed name; unknown names keep the default.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "bs" => Self::Bs,
            _ => Self::Del,
        }
    }

    /// Short label for a form control.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Del => "DEL",
            Self::Bs => "BS",
        }
    }
}

/// What the Delete key sends (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeleteMode {
    /// The usual `ESC [ 3 ~` sequence, the default before the choice existed.
    #[default]
    Sequence,
    /// DEL (`0x7f`).
    Del,
    /// BS (`0x08`).
    Bs,
}

impl DeleteMode {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 3] = [Self::Sequence, Self::Del, Self::Bs];

    /// The stored name.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Sequence => "default",
            Self::Del => "del",
            Self::Bs => "bs",
        }
    }

    /// Parses a stored or typed name; unknown names keep the default.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "del" => Self::Del,
            "bs" => Self::Bs,
            _ => Self::Sequence,
        }
    }

    /// Short label for a form control.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sequence => "ESC[3~",
            Self::Del => "DEL",
            Self::Bs => "BS",
        }
    }
}

/// What the Return key sends (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EnterMode {
    /// A single carriage return (`\r`), the default before the choice existed.
    #[default]
    Cr,
    /// A carriage return and line feed (`\r\n`).
    CrLf,
}

impl EnterMode {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::Cr, Self::CrLf];

    /// The stored name.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Cr => "cr",
            Self::CrLf => "crlf",
        }
    }

    /// Parses a stored or typed name; unknown names keep the default.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "crlf" => Self::CrLf,
            _ => Self::Cr,
        }
    }

    /// Short label for a form control.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Cr => "CR",
            Self::CrLf => "CRLF",
        }
    }

    /// The line break the terminal sends.
    #[must_use]
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Cr => b"\r",
            Self::CrLf => b"\r\n",
        }
    }
}

/// How one session encodes keys, text and line breaks (R2).
///
/// The default is exactly the byte behaviour every session had before per-host
/// settings existed: UTF-8, DEL for Backspace, `ESC [ 3 ~` for Delete and CR for
/// Enter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputPolicy {
    /// The session's character encoding.
    pub charset: TerminalCharset,
    /// Which byte Backspace sends.
    pub backspace: BackspaceMode,
    /// What Delete sends.
    pub delete: DeleteMode,
    /// What Return sends.
    pub enter: EnterMode,
}

impl InputPolicy {
    /// Reads the optional host settings into one policy, keeping the defaults for
    /// anything absent or unknown.
    #[must_use]
    pub fn from_names(
        charset: Option<&str>,
        backspace: Option<&str>,
        delete: Option<&str>,
        enter: Option<&str>,
    ) -> Self {
        Self {
            charset: charset
                .and_then(TerminalCharset::from_name)
                .unwrap_or_default(),
            backspace: backspace.map_or_else(BackspaceMode::default, BackspaceMode::from_name),
            delete: delete.map_or_else(DeleteMode::default, DeleteMode::from_name),
            enter: enter.map_or_else(EnterMode::default, EnterMode::from_name),
        }
    }

    /// Encodes one key with this session's mappings.
    #[must_use]
    pub fn encode_key(self, key: Key, modifiers: KeyModifiers, mode: TermMode) -> Option<Vec<u8>> {
        encode_key_with_policy(key, modifiers, mode, self)
    }

    /// Encodes typed or pasted text with this session's encoding and line endings.
    #[must_use]
    pub fn encode_text(self, text: &str) -> Vec<u8> {
        encode_text_with_policy(text, self)
    }

    /// Encodes a paste with this session's encoding and line endings.
    #[must_use]
    pub fn encode_paste(self, text: &str, mode: TermMode) -> Vec<u8> {
        encode_paste_with_policy(text, mode, self)
    }
}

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

/// The bytes a key press sends with the default input policy.
///
/// `None` means the key produces no bytes here: a plain printable character, a
/// combination reserved for a shell shortcut, or a key the terminal does not map.
#[must_use]
pub fn encode_key(key: Key, modifiers: KeyModifiers, mode: TermMode) -> Option<Vec<u8>> {
    encode_key_with_policy(key, modifiers, mode, InputPolicy::default())
}

/// The bytes a key press sends under a session's own input policy (R2).
#[must_use]
pub fn encode_key_with_policy(
    key: Key,
    modifiers: KeyModifiers,
    mode: TermMode,
    policy: InputPolicy,
) -> Option<Vec<u8>> {
    match key {
        Key::Character(character) => encode_character(character, modifiers, policy.charset),
        Key::Space => {
            if modifiers.control {
                Some(vec![0x00])
            } else {
                None
            }
        }
        Key::Enter => Some(with_prefix(policy.enter.bytes().to_vec(), modifiers)),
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
            vec![if modifiers.control {
                0x08
            } else {
                match policy.backspace {
                    BackspaceMode::Del => 0x7f,
                    BackspaceMode::Bs => 0x08,
                }
            }],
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
        Key::Delete => match policy.delete {
            DeleteMode::Sequence => Some(tilde_key(3, modifiers)),
            DeleteMode::Del => Some(with_prefix(vec![0x7f], modifiers)),
            DeleteMode::Bs => Some(with_prefix(vec![0x08], modifiers)),
        },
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
    encode_text_with_policy(text, InputPolicy::default())
}

/// Text typed through the text-input path under a session's own input policy (R2).
#[must_use]
pub fn encode_text_with_policy(text: &str, policy: InputPolicy) -> Vec<u8> {
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                // A CRLF pair is one Return; a lone CR stays as it is.
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                plain.push('\r');
            }
            '\n' => plain.push('\r'),
            character => plain.push(character),
        }
    }
    if policy.enter == EnterMode::CrLf {
        // Every normalised line break becomes CRLF for a session that asked for it.
        let mut normalized = String::with_capacity(plain.len() + 8);
        let mut characters = plain.chars().peekable();
        while let Some(character) = characters.next() {
            if character == '\r' && characters.peek() != Some(&'\n') {
                normalized.push('\r');
                normalized.push('\n');
            } else {
                normalized.push(character);
            }
        }
        return encode_charset_text(policy.charset, &normalized);
    }
    encode_charset_text(policy.charset, &plain)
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
    encode_paste_with_policy(text, mode, InputPolicy::default())
}

/// Pasted text under a session's own input policy (R2).
#[must_use]
pub fn encode_paste_with_policy(text: &str, mode: TermMode, policy: InputPolicy) -> Vec<u8> {
    let body = encode_text_with_policy(text, policy);
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        body
    }
}

/// Converts line feeds received from a serial device to CRLF when asked (R2).
///
/// The previous byte is carried across calls, so a CRLF pair split between two
/// reads or drains still produces one carriage return.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceivedLfNormalizer {
    last_was_cr: bool,
}

impl ReceivedLfNormalizer {
    /// Forgets the previous byte, for a new device or a reconnect.
    pub fn reset(&mut self) {
        self.last_was_cr = false;
    }

    /// Normalises one chunk, keeping whether its last byte was CR for the next one.
    #[must_use]
    pub fn normalize(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
        for &byte in bytes {
            if byte == b'\n' && !self.last_was_cr {
                out.push(b'\r');
            }
            out.push(byte);
            self.last_was_cr = byte == b'\r';
        }
        out
    }
}

fn encode_character(
    character: char,
    modifiers: KeyModifiers,
    charset: TerminalCharset,
) -> Option<Vec<u8>> {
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
        bytes.extend_from_slice(&encode_charset_text(charset, &character.to_string()));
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

        // Per-session mappings (R2): the default policy keeps every byte above,
        // and a custom host policy changes only Backspace, Delete, Enter and text.
        let policy = InputPolicy::default();
        assert_eq!(policy.charset, TerminalCharset::Utf8);
        for key in [Key::Backspace, Key::Delete, Key::Enter] {
            assert_eq!(
                encode_key_with_policy(key, NONE, normal, policy),
                encode_key(key, NONE, normal)
            );
        }
        let custom = InputPolicy::from_names(Some("gbk"), Some("bs"), Some("del"), Some("crlf"));
        assert_eq!(
            encode_key_with_policy(Key::Backspace, NONE, normal, custom),
            Some(vec![0x08])
        );
        assert_eq!(
            encode_key_with_policy(Key::Delete, NONE, normal, custom),
            Some(vec![0x7f])
        );
        assert_eq!(
            encode_key_with_policy(Key::Enter, NONE, normal, custom),
            Some(b"\r\n".to_vec())
        );
        assert_eq!(
            encode_text_with_policy("中\n", custom),
            vec![0xd6, 0xd0, b'\r', b'\n']
        );
        let mut normalizer = ReceivedLfNormalizer::default();
        assert_eq!(normalizer.normalize(b"a\r"), b"a\r");
        assert_eq!(
            normalizer.normalize(b"\nb\r\nc"),
            b"\nb\r\nc",
            "a CRLF split across chunks is not doubled"
        );
        assert_eq!(normalizer.normalize(b"\nd"), b"\r\nd");
        assert_eq!(
            encode_key_with_policy(Key::Character('中'), alt, normal, custom),
            Some(vec![0x1b, 0xd6, 0xd0]),
            "Alt-modified non-ASCII uses the session encoding"
        );
        crate::charset::tests::assert_charset_behaviour();
    }
}
