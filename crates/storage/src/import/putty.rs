//! PuTTY's saved sessions: the registry, or a `.reg` export of it.
//!
//! PuTTY keeps one key per session under
//! `HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions`, its name
//! percent-escaped. The values used are `HostName` (which may carry
//! `user@host`), `PortNumber`, `Protocol`, `UserName`, `PublicKeyFile`, and for a
//! serial session `SerialLine` and `SerialSpeed`. PuTTY writes every one of its
//! ~200 settings into every session, almost all of them terminal appearance, so
//! only the connection settings this import cannot carry over are reported as
//! ignored, and only when a session actually sets them.
//!
//! Both sources go through one mapping: the registry reader and the `.reg` parser
//! each produce the same list of values per session, so the mapping is tested on
//! any platform with `.reg` text. A credential is kept from either source only as
//! "set" (any non-empty, non-zero value) or "not set", never as its text.
//!
//! PuTTY escapes every byte of a session name outside printable ASCII as `%XX`,
//! and those bytes are the name in the Windows ANSI code page (GBK on a Chinese
//! system) as PuTTY saw it. The bytes are read only in the system's ANSI code
//! page, never tried as UTF-8 first: short GBK names such as "前" (`C7 B0`) are
//! also valid UTF-8 and would be misread. On a system whose ANSI code page is
//! UTF-8 (65001) that is UTF-8. Off Windows, where a `.reg` export has no code
//! page to go by, GBK is assumed.
//!
//! A failure names the file, the line and, unless it holds a secret, the value's
//! name; it never repeats the text of the line.

use std::path::Path;

use encoding_rs::Encoding;
use shellune_core::ProtocolKind;

use super::text::{decode_text, is_credential_name, setting_for_error};
use super::{
    ImportCandidate, ImportClient, SkippedSession, SourceError, SourceLocation, SourcePreview,
};

/// The registry key PuTTY's sessions live under, below `HKEY_CURRENT_USER`.
pub const SESSIONS_KEY: &str = r"Software\SimonTatham\PuTTY\Sessions";

const CLIENT: ImportClient = ImportClient::Putty;

/// One registry value of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    Text(String),
    Dword(u32),
    /// A binary, expandable or multi-string value; PuTTY uses none for the
    /// settings read here.
    Other,
}

/// One session key and its values, from either source.
pub(crate) struct RawSession {
    /// The key name as stored, still percent-escaped.
    pub(crate) key: String,
    pub(crate) values: Vec<(String, Value)>,
}

/// Connection settings that change where or how a session connects, and that a
/// saved host here does not take from PuTTY. Reported when set.
const REPORTED: &[(&str, &str)] = &[
    ("ProxyHost", "proxy"),
    ("PortForwardings", "port forwardings"),
    ("RemoteCommand", "remote command"),
    ("AgentFwd", "agent forwarding"),
    ("X11Forward", "X11 forwarding"),
    ("DetachedCertificate", "certificate"),
];

/// Reads PuTTY's sessions from the registry of the signed-in user.
///
/// # Errors
///
/// Returns the registry failure. A machine without PuTTY sessions yields an empty
/// preview rather than an error. On a system without a registry the call reports
/// that and reads nothing.
pub fn from_registry() -> Result<SourcePreview, SourceError> {
    let origin = format!(r"HKEY_CURRENT_USER\{SESSIONS_KEY}");
    let sessions = registry::read_sessions(SESSIONS_KEY, &origin)?;
    Ok(preview_of(&origin, sessions, ansi_code_page()))
}

/// Reads a `.reg` export.
///
/// # Errors
///
/// Returns the read, encoding or syntax failure with the line.
pub fn from_reg_file(path: &Path) -> Result<SourcePreview, SourceError> {
    let bytes = super::read_file(CLIENT, path)?;
    from_reg_bytes(path.display().to_string(), &bytes)
}

/// Reads a `.reg` export already in memory; `origin` names it in the preview.
///
/// # Errors
///
/// Returns the encoding or syntax failure with the line, and a failure when the
/// file holds no PuTTY session key at all.
pub fn from_reg_bytes(
    origin: impl Into<String>,
    bytes: &[u8],
) -> Result<SourcePreview, SourceError> {
    from_reg_bytes_in(origin.into(), bytes, ansi_code_page())
}

/// [`from_reg_bytes`] with the code page the session names were escaped in.
fn from_reg_bytes_in(
    origin: String,
    bytes: &[u8],
    code_page: &'static Encoding,
) -> Result<SourcePreview, SourceError> {
    let text = decode_text(bytes)
        .map_err(|error| SourceError::new(CLIENT, &origin, Some(error.location), error.reason))?;
    let sessions = parse_reg(&text).map_err(|(line, reason)| {
        SourceError::new(CLIENT, &origin, Some(SourceLocation::Line(line)), reason)
    })?;
    if sessions.is_empty() {
        return Err(SourceError::new(
            CLIENT,
            &origin,
            None,
            format!(r"the file holds no key under HKEY_CURRENT_USER\{SESSIONS_KEY}"),
        ));
    }
    Ok(preview_of(&origin, sessions, code_page))
}

fn preview_of(
    origin: &str,
    sessions: Vec<RawSession>,
    code_page: &'static Encoding,
) -> SourcePreview {
    let mut preview = SourcePreview::new(CLIENT, origin);
    for session in sessions {
        map_session(&mut preview, &session, code_page);
    }
    preview
}

/// The code page PuTTY's escaped session-name bytes are in: the system's ANSI
/// code page on Windows, GBK elsewhere or when it cannot be read.
fn ansi_code_page() -> &'static Encoding {
    registry::ansi_code_page()
        .and_then(encoding_for_code_page)
        .unwrap_or(encoding_rs::GBK)
}

/// The encoding of a Windows code page number, for the ANSI code pages Windows
/// uses as a system default.
fn encoding_for_code_page(code_page: u32) -> Option<&'static Encoding> {
    let label: &[u8] = match code_page {
        874 => b"windows-874",
        932 => b"shift_jis",
        936 => b"gbk",
        949 => b"euc-kr",
        950 => b"big5",
        1250 => b"windows-1250",
        1251 => b"windows-1251",
        1252 => b"windows-1252",
        1253 => b"windows-1253",
        1254 => b"windows-1254",
        1255 => b"windows-1255",
        1256 => b"windows-1256",
        1257 => b"windows-1257",
        1258 => b"windows-1258",
        54936 => b"gb18030",
        65001 => b"utf-8",
        _ => return None,
    };
    Encoding::for_label(label)
}

/// What a credential value becomes, from either source: only whether it is set.
fn credential(set: bool) -> Value {
    if set {
        Value::Other
    } else {
        Value::Text(String::new())
    }
}

/// The type of a value read from the registry, as far as this import tells them
/// apart. Only Windows has a registry; tests use it on every platform.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegKind {
    /// `REG_SZ` or `REG_EXPAND_SZ`: UTF-16LE text, usually ending in a NUL.
    Text,
    /// `REG_DWORD`: four little-endian bytes.
    Dword,
    /// Anything else.
    Other,
}

/// Turns one value as the registry stores it into a [`Value`], matching what the
/// `.reg` parser makes of the same value. A credential is never decoded.
#[cfg(any(windows, test))]
pub(crate) fn registry_value(name: &str, kind: RegKind, bytes: &[u8]) -> Value {
    if is_credential_name(name) {
        return credential(bytes.iter().any(|byte| *byte != 0));
    }
    match kind {
        RegKind::Text => {
            let mut units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            while units.last() == Some(&0) {
                units.pop();
            }
            String::from_utf16(&units).map_or(Value::Other, Value::Text)
        }
        RegKind::Dword => bytes
            .first_chunk::<4>()
            .map_or(Value::Other, |word| Value::Dword(u32::from_le_bytes(*word))),
        RegKind::Other => Value::Other,
    }
}

fn text<'a>(session: &'a RawSession, name: &str) -> Option<&'a str> {
    session
        .values
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| match value {
            Value::Text(text) => Some(text.trim()).filter(|text| !text.is_empty()),
            _ => None,
        })
}

fn dword(session: &RawSession, name: &str) -> Option<u32> {
    session
        .values
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| match value {
            Value::Dword(number) => Some(*number),
            Value::Text(text) => text.trim().parse().ok(),
            Value::Other => None,
        })
}

fn map_session(preview: &mut SourcePreview, session: &RawSession, code_page: &'static Encoding) {
    let name = unescape_session_name(&session.key, code_page);
    let origin = format!(r"Sessions\{}", session.key);
    if name == "Default Settings" {
        preview.skip(SkippedSession::new(
            name,
            origin,
            "PuTTY's template for new sessions, not a saved host",
        ));
        return;
    }
    let protocol_name = text(session, "Protocol")
        .unwrap_or("ssh")
        .to_ascii_lowercase();
    let protocol = match protocol_name.as_str() {
        "ssh" => ProtocolKind::Ssh,
        "telnet" => ProtocolKind::Telnet,
        "serial" => ProtocolKind::Serial,
        other => {
            preview.skip(SkippedSession::new(
                name,
                origin,
                format!("PuTTY {other} sessions are not supported"),
            ));
            return;
        }
    };

    let mut candidate = ImportCandidate::new(&name, protocol, origin);
    if protocol == ProtocolKind::Serial {
        candidate.set_address(text(session, "SerialLine"));
        candidate.baud = dword(session, "SerialSpeed").filter(|speed| *speed > 0);
    } else {
        let mut user = text(session, "UserName").map(str::to_owned);
        let mut host = text(session, "HostName").map(str::to_owned);
        // PuTTY accepts "user@host" in the host field.
        if let Some(full) = host.clone()
            && let Some((login, address)) = full.rsplit_once('@')
        {
            if user.is_none() && !login.is_empty() {
                user = Some(login.to_owned());
            }
            host = Some(address.to_owned());
        }
        candidate.set_address(host.as_deref());
        candidate.set_user(user.as_deref());
        candidate.port = dword(session, "PortNumber")
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0);
        if protocol == ProtocolKind::Ssh {
            candidate.set_identity_file(text(session, "PublicKeyFile"));
            if candidate
                .identity_file()
                .is_some_and(|path| path.to_ascii_lowercase().ends_with(".ppk"))
            {
                candidate.note(
                    "the private key is a PuTTY .ppk file; convert it to OpenSSH format if it does not load",
                );
            }
        }
    }

    for (key, value) in &session.values {
        if is_credential_name(key) && !matches!(value, Value::Text(text) if text.is_empty()) {
            candidate.credential_dropped = true;
        }
    }
    for (key, label) in REPORTED {
        let set = match session
            .values
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
        {
            Some(Value::Text(text)) => !text.trim().is_empty(),
            Some(Value::Dword(number)) => *number != 0,
            Some(Value::Other) | None => false,
        };
        // A proxy host means nothing while the proxy type is "none".
        let set = set && (*key != "ProxyHost" || dword(session, "ProxyMethod").unwrap_or(0) != 0);
        if set {
            preview.ignore(format!("{key} ({label})"));
            candidate.note(format!("the {label} setting was not imported"));
        }
    }
    preview.push(candidate);
}

/// Undoes PuTTY's escaping of a session name: `%XX` is one byte.
///
/// The bytes are read only in `code_page`, the ANSI code page PuTTY wrote them
/// in. They are not tried as UTF-8 first: many short names in a double-byte
/// code page are valid UTF-8 too (GBK "前" is `C7 B0`, UTF-8 "ǰ").
/// Undecodable bytes become U+FFFD.
///
/// A key made by hand (in regedit or a hand-written `.reg` file) may hold
/// literal non-ASCII characters rather than escapes; PuTTY shows those as they
/// are, so they are kept as they are. ASCII characters stay with the escaped
/// bytes around them, because PuTTY leaves a double-byte character's trail byte
/// unescaped when it is printable ASCII (GBK "癆" is `B0 41`, written `%B0A`).
fn unescape_session_name(key: &str, code_page: &'static Encoding) -> String {
    let mut name = String::with_capacity(key.len());
    let mut pending = Vec::new();
    let mut rest = key;
    while let Some(ch) = rest.chars().next() {
        if !ch.is_ascii() {
            flush_code_page_bytes(&mut name, &mut pending, code_page);
            name.push(ch);
            rest = &rest[ch.len_utf8()..];
            continue;
        }
        if ch == '%'
            && let Some(byte) = rest
                .get(1..3)
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            pending.push(byte);
            rest = &rest[3..];
            continue;
        }
        pending.push(ch as u8);
        rest = &rest[1..];
    }
    flush_code_page_bytes(&mut name, &mut pending, code_page);
    name
}

fn flush_code_page_bytes(name: &mut String, pending: &mut Vec<u8>, code_page: &'static Encoding) {
    if !pending.is_empty() {
        name.push_str(&code_page.decode_without_bom_handling(pending).0);
        pending.clear();
    }
}

/// Parses `.reg` text into the PuTTY session keys it holds.
///
/// Keys outside `...\PuTTY\Sessions\<name>` (host keys, Jump Lists, other
/// programs) are read for syntax and then left out.
fn parse_reg(text: &str) -> Result<Vec<RawSession>, (usize, String)> {
    let mut lines = text.lines().enumerate().peekable();
    // The header: the first non-blank line.
    loop {
        let Some((index, raw)) = lines.next() else {
            return Err((1, "the file is empty".to_owned()));
        };
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("Windows Registry Editor Version") || trimmed == "REGEDIT4" {
            break;
        }
        return Err((
            index + 1,
            "this is not a registry export: the first line must be \"Windows Registry Editor Version 5.00\"".to_owned(),
        ));
    }

    let prefix = format!(r"hkey_current_user\{}\", SESSIONS_KEY.to_ascii_lowercase());
    let mut sessions: Vec<RawSession> = Vec::new();
    let mut current: Option<usize> = None;
    let mut in_key = false;
    while let Some((index, raw)) = lines.next() {
        let line = index + 1;
        let mut statement = raw.trim().to_owned();
        if statement.is_empty() || statement.starts_with(';') {
            continue;
        }
        // A value may continue over several lines, each but the last ending in "\".
        while statement.ends_with('\\') && !statement.starts_with('[') {
            statement.pop();
            match lines.next() {
                Some((_, next)) => statement.push_str(next.trim()),
                None => {
                    return Err((
                        line,
                        "the value continues past the end of the file".to_owned(),
                    ));
                }
            }
        }
        if let Some(rest) = statement.strip_prefix('[') {
            let Some(path) = rest.strip_suffix(']') else {
                return Err((line, "the key header has no closing \"]\"".to_owned()));
            };
            in_key = true;
            current = None;
            if path.starts_with('-') {
                continue;
            }
            let lower = path.to_ascii_lowercase();
            if let Some(name) = lower.strip_prefix(&prefix)
                && !name.is_empty()
                && !name.contains('\\')
            {
                let key = path[path.len() - name.len()..].to_owned();
                sessions.push(RawSession {
                    key,
                    values: Vec::new(),
                });
                current = Some(sessions.len() - 1);
            }
            continue;
        }
        if !in_key {
            return Err((line, "a value appears before any key".to_owned()));
        }
        let (name, value) = parse_value_line(&statement).map_err(|reason| (line, reason))?;
        if let Some(index) = current
            && let Some(value) = value
        {
            sessions[index].values.push((name, value));
        }
    }
    Ok(sessions)
}

/// Parses `"Name"=value` or `@=value`; `None` is a deleted value.
///
/// A credential comes back only as set or not set (see [`credential`]). An error
/// names the value unless it is a credential, and never repeats the line.
fn parse_value_line(statement: &str) -> Result<(String, Option<Value>), String> {
    let (name, rest) = if let Some(rest) = statement.strip_prefix('@') {
        (String::new(), rest)
    } else if statement.starts_with('"') {
        let (name, consumed) = parse_quoted(statement)?;
        (name, &statement[consumed..])
    } else {
        return Err("the line is not a registry value (\"Name\"=value)".to_owned());
    };
    let shown = setting_for_error(&name);
    let Some(data) = rest.trim_start().strip_prefix('=') else {
        return Err(format!("the value {shown} has no \"=\""));
    };
    let data = data.trim();
    if data == "-" {
        return Ok((name, None));
    }
    let value = if data.starts_with('"') {
        let (text, consumed) = parse_quoted(data)?;
        if !data[consumed..].trim().is_empty() {
            return Err(format!("unexpected text after the value of {shown}"));
        }
        Value::Text(text)
    } else if let Some(hex) = data.strip_prefix("dword:") {
        let number = u32::from_str_radix(hex.trim(), 16)
            .map_err(|_| format!("the value of {shown} is not a valid dword"))?;
        Value::Dword(number)
    } else if let Some(rest) = data.strip_prefix("hex") {
        if is_credential_name(&name) {
            // `hex:` or `hex(n):`, then comma-separated bytes; anything that is
            // not a zero byte counts as set.
            let bytes = rest.split_once(':').map_or("", |(_, bytes)| bytes);
            let set = bytes
                .split(',')
                .map(str::trim)
                .filter(|byte| !byte.is_empty())
                .any(|byte| u8::from_str_radix(byte, 16) != Ok(0));
            return Ok((name, Some(credential(set))));
        }
        Value::Other
    } else {
        return Err(format!(
            "the value of {shown} has a type this import does not read"
        ));
    };
    if is_credential_name(&name) {
        let set = match &value {
            Value::Text(text) => !text.is_empty(),
            Value::Dword(number) => *number != 0,
            Value::Other => true,
        };
        return Ok((name, Some(credential(set))));
    }
    Ok((name, Some(value)))
}

/// Reads a `.reg` quoted string from the start of `text`; returns the string and
/// how many bytes it took, quotes included.
fn parse_quoted(text: &str) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut chars = text.char_indices();
    chars.next(); // the opening quote
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some((_, escaped)) => out.push(escaped),
                None => break,
            },
            '"' => return Ok((out, index + 1)),
            _ => out.push(ch),
        }
    }
    Err("a quoted string is not closed".to_owned())
}

#[cfg(windows)]
mod registry {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, REG_EXPAND_SZ, REG_SZ};

    use super::{CLIENT, RawSession, RegKind, registry_value};
    use crate::import::SourceError;

    /// Reads every session key below `path` (relative to `HKEY_CURRENT_USER`).
    pub(super) fn read_sessions(path: &str, origin: &str) -> Result<Vec<RawSession>, SourceError> {
        let fail =
            |error: std::io::Error| SourceError::new(CLIENT, origin, None, error.to_string());
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let sessions = match user.open_subkey(path) {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(fail(error)),
        };
        let mut out = Vec::new();
        for name in sessions.enum_keys() {
            let name = name.map_err(fail)?;
            let key = sessions.open_subkey(&name).map_err(fail)?;
            let mut values = Vec::new();
            for entry in key.enum_values() {
                let (value_name, raw) = entry.map_err(fail)?;
                let kind = match raw.vtype {
                    REG_SZ | REG_EXPAND_SZ => RegKind::Text,
                    REG_DWORD => RegKind::Dword,
                    _ => RegKind::Other,
                };
                let value = registry_value(&value_name, kind, &raw.bytes);
                values.push((value_name, value));
            }
            out.push(RawSession { key: name, values });
        }
        Ok(out)
    }

    /// The system's ANSI code page (`ACP`), the one PuTTY's escaped session-name
    /// bytes are in.
    pub(super) fn ansi_code_page() -> Option<u32> {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SYSTEM\CurrentControlSet\Control\Nls\CodePage")
            .and_then(|key| key.get_value::<String, _>("ACP"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
    }
}

#[cfg(not(windows))]
mod registry {
    use super::{CLIENT, RawSession};
    use crate::import::SourceError;

    pub(super) fn read_sessions(_path: &str, origin: &str) -> Result<Vec<RawSession>, SourceError> {
        Err(SourceError::new(
            CLIENT,
            origin,
            None,
            "the registry exists only on Windows; export the PuTTY sessions to a .reg file and import that",
        ))
    }

    /// There is no ANSI code page off Windows.
    pub(super) fn ansi_code_page() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions]

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Default%20Settings]
"HostName"=""
"Protocol"="ssh"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\web%20one]
"HostName"="deploy@web1.example.com"
"PortNumber"=dword:00000016
"Protocol"="ssh"
"UserName"=""
"PublicKeyFile"="C:\\Users\\me\\keys\\web.ppk"
"Password"="should-never-appear"
"PortForwardings"="L8080=localhost:80"
"Colour0"="187,187,187"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\switch]
"HostName"="10.0.0.2"
"PortNumber"=dword:00000017
"Protocol"="telnet"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\console]
"Protocol"="serial"
"SerialLine"="COM3"
"SerialSpeed"=dword:0001c200

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\legacy]
"HostName"="old.example"
"Protocol"="rlogin"
"Wordness0"=hex:00,00,\
  00,00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\SshHostKeys]
"ssh-ed25519@22:web1"="0x1234"
"#;

    #[test]
    fn a_reg_export_maps_hosts_ports_users_keys_and_protocols() {
        let preview = from_reg_bytes("putty.reg", SAMPLE.as_bytes()).expect("parses");
        let candidates = preview.candidates();
        assert_eq!(candidates.len(), 3);

        let web = &candidates[0];
        assert_eq!(web.name(), "web one");
        assert_eq!(web.protocol(), ProtocolKind::Ssh);
        assert_eq!(web.address(), Some("web1.example.com"));
        assert_eq!(web.user(), Some("deploy"));
        assert_eq!(web.port(), Some(22));
        assert_eq!(web.identity_file(), Some(r"C:\Users\me\keys\web.ppk"));
        assert!(web.credential_dropped());

        let switch = &candidates[1];
        assert_eq!(switch.protocol(), ProtocolKind::Telnet);
        assert_eq!(switch.port(), Some(23));

        let console = &candidates[2];
        assert_eq!(console.protocol(), ProtocolKind::Serial);
        assert_eq!(console.address(), Some("COM3"));
        assert_eq!(console.baud(), Some(115_200));

        let skipped: Vec<&str> = preview.skipped().iter().map(SkippedSession::name).collect();
        assert_eq!(skipped, ["Default Settings", "legacy"]);
        assert!(preview.skipped()[1].reason().contains("rlogin"));
        assert_eq!(
            preview
                .ignored_fields()
                .get("PortForwardings (port forwardings)"),
            Some(&1)
        );
        assert!(!format!("{preview:?}").contains("should-never-appear"));
    }

    #[test]
    fn a_utf16_export_is_read() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in SAMPLE.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let preview = from_reg_bytes("putty.reg", &bytes).expect("parses");
        assert_eq!(preview.candidates().len(), 3);
    }

    #[test]
    fn a_file_that_is_not_an_export_is_refused_with_its_line() {
        let error = from_reg_bytes("notes.txt", b"\nhello\n").expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(2)));
    }

    #[test]
    fn a_broken_value_is_refused_with_its_line() {
        let text = "Windows Registry Editor Version 5.00\n\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\a]\n\"PortNumber\"=dword:zz\n";
        let error = from_reg_bytes("bad.reg", text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(4)));
        assert_eq!(error.client(), ImportClient::Putty);
    }

    #[test]
    fn an_export_without_sessions_is_refused() {
        let text = "Windows Registry Editor Version 5.00\n\n[HKEY_CURRENT_USER\\Software\\Other]\n\"a\"=\"b\"\n";
        assert!(from_reg_bytes("other.reg", text.as_bytes()).is_err());
    }

    #[test]
    fn session_names_are_unescaped() {
        assert_eq!(
            unescape_session_name("a%20b%2Fc", encoding_rs::GBK),
            "a b/c"
        );
        assert_eq!(unescape_session_name("100%", encoding_rs::GBK), "100%");
    }

    #[test]
    fn a_chinese_session_name_in_the_ansi_code_page_is_read() {
        // "生产-数据库" as PuTTY escapes it on a Chinese (GBK, code page 936) system.
        let gbk = "%C9%FA%B2%FA-%CA%FD%BE%DD%BF%E2";
        assert_eq!(unescape_session_name(gbk, encoding_rs::GBK), "生产-数据库");
        // On a system whose ANSI code page is UTF-8, the UTF-8 bytes are read.
        let utf8 = "%E7%94%9F%E4%BA%A7-%E6%95%B0%E6%8D%AE%E5%BA%93";
        assert_eq!(
            unescape_session_name(utf8, encoding_rs::UTF_8),
            "生产-数据库"
        );
        // ASCII names read the same in any code page.
        for code_page in [encoding_rs::GBK, encoding_rs::UTF_8, encoding_rs::BIG5] {
            assert_eq!(unescape_session_name("web-1%20db", code_page), "web-1 db");
        }
    }

    /// GBK names whose bytes happen to be valid UTF-8 too.
    const SINGLE_CHARACTER_GBK_NAMES: &[(&str, &str)] = &[
        ("%C7%B0", "前"),
        ("%CE%AC", "维"),
        ("%D6%BE", "志"),
        ("db%C7%B0", "db前"),
    ];

    #[test]
    fn a_single_character_gbk_name_is_not_misread_as_utf8() {
        // The bytes are valid UTF-8 too, which is what used to mislead the import.
        for raw in [
            &[0xC7, 0xB0][..],
            &[0xCE, 0xAC],
            &[0xD6, 0xBE],
            b"db\xC7\xB0",
        ] {
            assert!(std::str::from_utf8(raw).is_ok(), "{raw:02X?}");
        }
        for (escaped, name) in SINGLE_CHARACTER_GBK_NAMES {
            assert_eq!(unescape_session_name(escaped, encoding_rs::GBK), *name);
        }
    }

    #[test]
    fn literal_characters_in_a_hand_made_key_are_kept() {
        assert_eq!(unescape_session_name("生产", encoding_rs::GBK), "生产");
        assert_eq!(
            unescape_session_name("生产%20%C7%B0-db", encoding_rs::GBK),
            "生产 前-db"
        );
        // A GBK trail byte in the printable ASCII range is written unescaped.
        assert_eq!(unescape_session_name("%B0A", encoding_rs::GBK), "癆");
        // "%+1" is not an escape.
        assert_eq!(unescape_session_name("a%+1", encoding_rs::GBK), "a%+1");
    }

    #[test]
    fn a_reg_export_keeps_single_character_gbk_session_names() {
        let mut text = String::from("Windows Registry Editor Version 5.00\r\n");
        for (index, (escaped, _)) in SINGLE_CHARACTER_GBK_NAMES.iter().enumerate() {
            text.push_str(&format!(
                "\r\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\{escaped}]\r\n\
\"HostName\"=\"10.0.0.{index}\"\r\n\"Protocol\"=\"ssh\"\r\n"
            ));
        }
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let preview =
            from_reg_bytes_in("putty.reg".to_owned(), &bytes, encoding_rs::GBK).expect("parses");
        let names: Vec<&str> = preview.candidates().iter().map(|c| c.name()).collect();
        let expected: Vec<&str> = SINGLE_CHARACTER_GBK_NAMES
            .iter()
            .map(|(_, name)| *name)
            .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn a_reg_export_from_a_chinese_system_keeps_its_session_names() {
        let text = "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\%C9%FA%B2%FA%20web]\r\n\
\"HostName\"=\"ops@10.0.0.9\"\r\n\
\"Protocol\"=\"ssh\"\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let preview =
            from_reg_bytes_in("putty.reg".to_owned(), &bytes, encoding_rs::GBK).expect("parses");
        assert_eq!(preview.candidates()[0].name(), "生产 web");
    }

    #[test]
    fn windows_code_pages_map_to_their_encodings() {
        assert_eq!(encoding_for_code_page(936), Some(encoding_rs::GBK));
        assert_eq!(encoding_for_code_page(950), Some(encoding_rs::BIG5));
        assert_eq!(encoding_for_code_page(932), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(
            encoding_for_code_page(1252),
            Some(encoding_rs::WINDOWS_1252)
        );
        assert_eq!(encoding_for_code_page(65001), Some(encoding_rs::UTF_8));
        assert_eq!(encoding_for_code_page(37), None);
        // Whatever the system says, some encoding is always chosen.
        let _ = ansi_code_page();
    }

    #[test]
    fn a_broken_line_is_refused_without_repeating_its_text() {
        let header = "Windows Registry Editor Version 5.00\n\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\a]\n";
        for (line, needle) in [
            ("Password=\"hunter2\"", "hunter2"),
            ("\"ProxyPassword\"=dword:hunter2", "hunter2"),
            ("\"ProxyPassword\"\"hunter2\"", "hunter2"),
            ("\"ProxyPassword\"=\"hunter2\" trailing", "hunter2"),
            ("\"ProxyPassword\"=bogus:hunter2", "hunter2"),
            ("[HKEY_CURRENT_USER\\hunter2", "hunter2"),
        ] {
            let text = format!("{header}{line}\n");
            let error = from_reg_bytes("bad.reg", text.as_bytes()).expect_err("refused");
            assert_eq!(error.location(), Some(&SourceLocation::Line(4)), "{line}");
            assert!(!error.to_string().contains(needle), "{error}");
            assert!(!error.to_string().contains("ProxyPassword"), "{error}");
        }
    }

    #[test]
    fn a_credential_counts_as_set_the_same_way_from_both_sources() {
        let utf16 = |text: &str| -> Vec<u8> {
            text.encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect()
        };
        // Empty, zero and absent are "not set" from either source.
        for (reg_line, kind, bytes, set) in [
            ("\"ProxyPassword\"=\"\"", RegKind::Text, utf16(""), false),
            ("\"ProxyPassword\"=\"pw\"", RegKind::Text, utf16("pw"), true),
            (
                "\"ProxyPassword\"=dword:00000000",
                RegKind::Dword,
                vec![0; 4],
                false,
            ),
            (
                "\"ProxyPassword\"=dword:00000001",
                RegKind::Dword,
                vec![1, 0, 0, 0],
                true,
            ),
            (
                "\"ProxyPassword\"=hex:00,00",
                RegKind::Other,
                vec![0, 0],
                false,
            ),
            (
                "\"ProxyPassword\"=hex:00,7f",
                RegKind::Other,
                vec![0, 0x7f],
                true,
            ),
            ("\"ProxyPassword\"=hex:", RegKind::Other, Vec::new(), false),
        ] {
            let (_, from_reg) = parse_value_line(reg_line).expect("parses");
            let from_registry = registry_value("ProxyPassword", kind, &bytes);
            assert_eq!(from_reg, Some(from_registry.clone()), "{reg_line}");
            let dropped = !matches!(from_registry, Value::Text(ref text) if text.is_empty());
            assert_eq!(dropped, set, "{reg_line}");
            assert!(!format!("{from_registry:?}").contains("pw"));
        }
    }

    #[test]
    fn registry_values_decode_like_their_reg_text() {
        let utf16: Vec<u8> = "web1.example.com\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            registry_value("HostName", RegKind::Text, &utf16),
            Value::Text("web1.example.com".to_owned())
        );
        assert_eq!(
            registry_value("PortNumber", RegKind::Dword, &[0x16, 0, 0, 0]),
            Value::Dword(22)
        );
        assert_eq!(
            registry_value("PortNumber", RegKind::Dword, &[0x16]),
            Value::Other
        );
        assert_eq!(
            registry_value("Wordness0", RegKind::Other, &[1, 2]),
            Value::Other
        );
    }

    /// The live registry reader, against a throwaway key of the signed-in user.
    #[cfg(windows)]
    #[test]
    fn the_registry_reader_maps_sessions_like_a_reg_export() {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        let path = format!(
            r"Software\Shellune\ImportTest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        );
        let user = RegKey::predef(HKEY_CURRENT_USER);
        struct Cleanup<'a>(&'a RegKey, &'a str);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = self.0.delete_subkey_all(self.1);
            }
        }
        let (root, _) = user.create_subkey(&path).expect("test key");
        let _cleanup = Cleanup(&user, &path);
        let (web, _) = root.create_subkey("%C9%FA%B2%FA%20web").expect("session");
        web.set_value("HostName", &"deploy@web1.example.com".to_owned())
            .expect("value");
        web.set_value("PortNumber", &22u32).expect("value");
        web.set_value("Protocol", &"ssh".to_owned()).expect("value");
        web.set_value("ProxyPassword", &"hunter2".to_owned())
            .expect("value");
        let (plain, _) = root.create_subkey("switch").expect("session");
        plain
            .set_value("HostName", &"10.0.0.2".to_owned())
            .expect("value");
        plain
            .set_value("Protocol", &"telnet".to_owned())
            .expect("value");
        plain
            .set_value("ProxyPassword", &String::new())
            .expect("value");
        plain.set_value("PortNumber", &23u32).expect("value");

        for (index, (escaped, _)) in SINGLE_CHARACTER_GBK_NAMES.iter().enumerate() {
            let (single, _) = root.create_subkey(escaped).expect("session");
            single
                .set_value("HostName", &format!("10.0.1.{index}"))
                .expect("value");
            single
                .set_value("Protocol", &"serial".to_owned())
                .expect("value");
            single
                .set_value("SerialLine", &format!("COM{}", index + 1))
                .expect("value");
        }

        let sessions = registry::read_sessions(&path, "test").expect("read");
        let preview = preview_of("test", sessions, encoding_rs::GBK);
        assert_eq!(preview.candidates().len(), 6, "{preview:?}");
        for (index, (_, name)) in SINGLE_CHARACTER_GBK_NAMES.iter().enumerate() {
            let line = format!("COM{}", index + 1);
            let single = preview
                .candidates()
                .iter()
                .find(|candidate| candidate.address() == Some(line.as_str()))
                .expect("session");
            assert_eq!(single.name(), *name);
        }
        let find = |protocol| {
            preview
                .candidates()
                .iter()
                .find(|candidate| candidate.protocol() == protocol)
                .expect("session")
        };
        let (web, switch) = (find(ProtocolKind::Ssh), find(ProtocolKind::Telnet));
        assert_eq!(web.name(), "生产 web");
        assert_eq!(web.target(), "deploy@web1.example.com:22");
        assert!(web.credential_dropped());
        assert_eq!(switch.protocol(), ProtocolKind::Telnet);
        assert_eq!(switch.port(), Some(23));
        assert!(!switch.credential_dropped());
        assert!(!format!("{preview:?}").contains("hunter2"));

        let missing = registry::read_sessions(&format!(r"{path}\absent"), "test").expect("read");
        assert!(missing.is_empty());
    }
}
