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
//! any platform with `.reg` text.

use std::path::Path;

use shellune_core::ProtocolKind;

use super::text::{decode_text, is_credential_name};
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
    let sessions = registry::read_sessions(&origin)?;
    Ok(preview_of(&origin, sessions))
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
    let origin = origin.into();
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
    Ok(preview_of(&origin, sessions))
}

fn preview_of(origin: &str, sessions: Vec<RawSession>) -> SourcePreview {
    let mut preview = SourcePreview::new(CLIENT, origin);
    for session in sessions {
        map_session(&mut preview, &session);
    }
    preview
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

fn map_session(preview: &mut SourcePreview, session: &RawSession) {
    let name = unescape_session_name(&session.key);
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
fn unescape_session_name(key: &str) -> String {
    let bytes = key.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Some(byte) = key
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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
                return Err((line, format!("the key header {statement:?} is not closed")));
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
            // A credential's text is not kept: only that it is set matters.
            let value = match value {
                Value::Text(text) if is_credential_name(&name) && !text.is_empty() => Value::Other,
                other => other,
            };
            sessions[index].values.push((name, value));
        }
    }
    Ok(sessions)
}

/// Parses `"Name"=value` or `@=value`; `None` is a deleted value.
fn parse_value_line(statement: &str) -> Result<(String, Option<Value>), String> {
    let (name, rest) = if let Some(rest) = statement.strip_prefix('@') {
        (String::new(), rest)
    } else if statement.starts_with('"') {
        let (name, consumed) = parse_quoted(statement)?;
        (name, &statement[consumed..])
    } else {
        return Err(format!("{statement:?} is not a registry value"));
    };
    let Some(data) = rest.trim_start().strip_prefix('=') else {
        return Err(format!("the value {name:?} has no \"=\""));
    };
    let data = data.trim();
    if data == "-" {
        return Ok((name, None));
    }
    if data.starts_with('"') {
        let (text, consumed) = parse_quoted(data)?;
        if !data[consumed..].trim().is_empty() {
            return Err(format!("unexpected text after the value of {name:?}"));
        }
        return Ok((name, Some(Value::Text(text))));
    }
    if let Some(hex) = data.strip_prefix("dword:") {
        let number = u32::from_str_radix(hex.trim(), 16)
            .map_err(|_| format!("the value of {name:?} is not a valid dword"))?;
        return Ok((name, Some(Value::Dword(number))));
    }
    if data.starts_with("hex") {
        return Ok((name, Some(Value::Other)));
    }
    Err(format!(
        "the value of {name:?} has a type this import does not read"
    ))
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
    use winreg::enums::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ};

    use super::{CLIENT, RawSession, SESSIONS_KEY, Value};
    use crate::import::SourceError;

    pub(super) fn read_sessions(origin: &str) -> Result<Vec<RawSession>, SourceError> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let sessions = match user.open_subkey(SESSIONS_KEY) {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(SourceError::new(CLIENT, origin, None, error.to_string())),
        };
        let mut out = Vec::new();
        for name in sessions.enum_keys() {
            let name =
                name.map_err(|error| SourceError::new(CLIENT, origin, None, error.to_string()))?;
            let key = sessions
                .open_subkey(&name)
                .map_err(|error| SourceError::new(CLIENT, origin, None, error.to_string()))?;
            let mut values = Vec::new();
            for entry in key.enum_values() {
                let (value_name, raw) = entry
                    .map_err(|error| SourceError::new(CLIENT, origin, None, error.to_string()))?;
                // A credential is never decoded: only that it is set matters.
                let value = if super::is_credential_name(&value_name) {
                    if raw.bytes.iter().any(|byte| *byte != 0) {
                        Value::Other
                    } else {
                        Value::Text(String::new())
                    }
                } else {
                    match raw.vtype {
                        REG_SZ => winreg::types::FromRegValue::from_reg_value(&raw)
                            .map(Value::Text)
                            .unwrap_or(Value::Other),
                        REG_DWORD => winreg::types::FromRegValue::from_reg_value(&raw)
                            .map(Value::Dword)
                            .unwrap_or(Value::Other),
                        _ => Value::Other,
                    }
                };
                values.push((value_name, value));
            }
            out.push(RawSession { key: name, values });
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
mod registry {
    use super::{CLIENT, RawSession};
    use crate::import::SourceError;

    pub(super) fn read_sessions(origin: &str) -> Result<Vec<RawSession>, SourceError> {
        Err(SourceError::new(
            CLIENT,
            origin,
            None,
            "the registry exists only on Windows; export the PuTTY sessions to a .reg file and import that",
        ))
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
        assert_eq!(unescape_session_name("a%20b%2Fc"), "a b/c");
        assert_eq!(unescape_session_name("100%"), "100%");
    }
}
