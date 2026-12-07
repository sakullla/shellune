//! Turning another client's file into text and lines, with the position of the
//! first thing that could not be read.
//!
//! The exported files this module reads come in three encodings in practice:
//! UTF-8 (with or without a byte order mark), UTF-16LE with a mark (regedit and
//! Xshell), and UTF-16 without one. Anything that is not valid in the encoding
//! the bytes announce is refused with the line it is on, instead of being decoded
//! with replacement characters into a host name nobody can reach.

use super::SourceLocation;

/// Why the bytes are not text, and where the first bad byte is.
pub(crate) struct DecodeError {
    pub(crate) location: SourceLocation,
    pub(crate) reason: String,
}

/// Decodes a whole file.
///
/// A byte order mark decides the encoding. Without one, a file whose second byte
/// is zero and first is not is read as UTF-16LE (an ASCII first character in that
/// encoding), and anything else must be UTF-8.
pub(crate) fn decode_text(bytes: &[u8]) -> Result<String, DecodeError> {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        let body = &bytes[bom..];
        if encoding == encoding_rs::UTF_8 {
            return decode_utf8(body, bom);
        }
        let little = encoding == encoding_rs::UTF_16LE;
        return decode_utf16(body, bom, little, encoding.name());
    }
    if bytes.len() >= 2 && bytes[0] != 0 && bytes[1] == 0 {
        return decode_utf16(bytes, 0, true, "UTF-16LE");
    }
    decode_utf8(bytes, 0)
}

fn decode_utf8(body: &[u8], offset: usize) -> Result<String, DecodeError> {
    match std::str::from_utf8(body) {
        Ok(text) => Ok(text.to_owned()),
        Err(error) => {
            let valid = &body[..error.valid_up_to()];
            // The prefix is valid by construction.
            let prefix = std::str::from_utf8(valid).unwrap_or_default();
            Err(DecodeError {
                location: SourceLocation::Line(line_of(prefix)),
                reason: format!(
                    "the text is not valid UTF-8 (byte {}); save the file as UTF-8 or UTF-16 and try again",
                    offset + error.valid_up_to()
                ),
            })
        }
    }
}

fn decode_utf16(
    body: &[u8],
    offset: usize,
    little: bool,
    name: &str,
) -> Result<String, DecodeError> {
    if !body.len().is_multiple_of(2) {
        let text = String::from_utf16_lossy(&units(body, little));
        return Err(DecodeError {
            location: SourceLocation::Line(line_of(&text)),
            reason: format!("the {name} text ends in the middle of a character"),
        });
    }
    let units = units(body, little);
    let mut text = String::with_capacity(units.len());
    for (index, decoded) in char::decode_utf16(units.iter().copied()).enumerate() {
        match decoded {
            Ok(ch) => text.push(ch),
            Err(_) => {
                return Err(DecodeError {
                    location: SourceLocation::Line(line_of(&text)),
                    reason: format!("the text is not valid {name} (byte {})", offset + index * 2),
                });
            }
        }
    }
    Ok(text)
}

fn units(body: &[u8], little: bool) -> Vec<u16> {
    body.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little {
                u16::from_le_bytes(*pair)
            } else {
                u16::from_be_bytes(*pair)
            }
        })
        .collect()
}

/// The one-based line the end of `prefix` is on.
pub(crate) fn line_of(prefix: &str) -> usize {
    prefix.bytes().filter(|byte| *byte == b'\n').count() + 1
}

/// One `key=value` line of an INI file.
pub(crate) struct IniEntry {
    pub(crate) key: String,
    pub(crate) value: String,
    pub(crate) line: usize,
}

/// One `[section]` and its lines.
pub(crate) struct IniSection {
    pub(crate) name: String,
    pub(crate) line: usize,
    pub(crate) entries: Vec<IniEntry>,
    /// Lines in the section that are neither a comment nor `key=value`.
    pub(crate) malformed: Vec<usize>,
}

impl IniSection {
    /// The value of the first entry named `key`, compared without case.
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.key.eq_ignore_ascii_case(key))
            .map(|entry| entry.value.as_str())
    }
}

/// Splits INI text into sections.
///
/// Lines before the first header belong to a section with an empty name. A header
/// that does not close is a syntax error; a line without `=` is kept in
/// [`IniSection::malformed`] so a reader can refuse it only in the sections it
/// actually uses.
pub(crate) fn parse_ini(text: &str) -> Result<Vec<IniSection>, (usize, String)> {
    let mut sections = vec![IniSection {
        name: String::new(),
        line: 0,
        entries: Vec::new(),
        malformed: Vec::new(),
    }];
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let Some(name) = rest.strip_suffix(']') else {
                // The line is not quoted back: a broken line may hold a secret.
                return Err((line, "the section header has no closing \"]\"".to_owned()));
            };
            sections.push(IniSection {
                name: name.trim().to_owned(),
                line,
                entries: Vec::new(),
                malformed: Vec::new(),
            });
            continue;
        }
        let section = sections.last_mut().expect("there is always one section");
        match trimmed.split_once('=') {
            Some((key, value)) => section.entries.push(IniEntry {
                key: key.trim().to_owned(),
                value: value.trim().to_owned(),
                line,
            }),
            None => section.malformed.push(line),
        }
    }
    Ok(sections)
}

/// Whether a setting's name says it holds a password or another secret.
///
/// Such a value is never read into a candidate: the name is enough to tell the
/// preview a credential was left behind.
pub(crate) fn is_credential_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "credential",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

/// How a failure names a setting: its name in quotes, or only "a credential
/// setting" when the name itself says it holds a secret.
///
/// Errors name the client, the file, the line and this; never the value.
pub(crate) fn setting_for_error(name: &str) -> String {
    if is_credential_name(name) {
        "a credential setting".to_owned()
    } else {
        format!("{name:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16le_with_a_mark_is_read() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "Host=例子\r\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&bytes).ok().as_deref(), Some("Host=例子\r\n"));
    }

    #[test]
    fn utf16le_without_a_mark_is_recognised() {
        let mut bytes = Vec::new();
        for unit in "[A]\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&bytes).ok().as_deref(), Some("[A]\n"));
    }

    #[test]
    fn invalid_utf8_names_the_line() {
        let bytes = b"one\ntwo\nth\xffree\n";
        let Err(error) = decode_text(bytes) else {
            panic!("invalid UTF-8 must be refused");
        };
        assert_eq!(error.location, SourceLocation::Line(3));
        assert!(error.reason.contains("UTF-8"));
    }

    #[test]
    fn a_lone_surrogate_in_utf16_is_refused_with_its_line() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "a\nb".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&0xD800u16.to_le_bytes());
        bytes.extend_from_slice(&u16::from(b'c').to_le_bytes());
        let Err(error) = decode_text(&bytes) else {
            panic!("a lone surrogate must be refused");
        };
        assert_eq!(error.location, SourceLocation::Line(2));
    }

    #[test]
    fn an_unclosed_header_is_a_syntax_error() {
        let Err((line, reason)) = parse_ini("a=1\n[Password=hunter2\n") else {
            panic!("an unclosed header must be refused");
        };
        assert_eq!(line, 2);
        assert!(!reason.contains("hunter2"), "{reason}");
    }

    #[test]
    fn credential_names_are_recognised() {
        assert!(is_credential_name("Password V2"));
        assert!(is_credential_name("Passphrase"));
        assert!(!is_credential_name("UserName"));
    }

    #[test]
    fn errors_name_a_setting_unless_it_is_a_secret() {
        assert_eq!(setting_for_error("Port"), "\"Port\"");
        assert_eq!(setting_for_error("Password V2"), "a credential setting");
    }
}
