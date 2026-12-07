//! Xshell's session files (`.xsh`).
//!
//! A session is an INI file, usually UTF-16LE with a byte order mark and
//! sometimes UTF-8. The values used are `[CONNECTION] Host`, `Port` and
//! `Protocol`, and `[CONNECTION:AUTHENTICATION] UserName` and `UserKey`. Xshell
//! names its private keys by their name in its own key store rather than by a
//! path, so a key that does not look like a path is reported for the user to pick
//! again. A session directory is read recursively and every folder below it
//! becomes a group.

use std::path::{Path, PathBuf};

use shellune_core::ProtocolKind;

use super::text::{IniSection, is_credential_name, parse_ini};
use super::{
    ImportCandidate, ImportClient, SkippedSession, SourceError, SourceLocation, SourcePreview,
};

const CLIENT: ImportClient = ImportClient::Xshell;

/// Reads one `.xsh` file, or every `.xsh` file below a directory.
///
/// # Errors
///
/// Returns the first file that could not be read, decoded or parsed, or a failure
/// when a directory holds no session file at all.
pub fn from_path(path: &Path) -> Result<SourcePreview, SourceError> {
    if !path.is_dir() {
        let bytes = super::read_file(CLIENT, path)?;
        let name = session_name(path);
        return from_bytes(path.display().to_string(), &name, &[], &bytes);
    }
    let mut files = Vec::new();
    collect(path, path, &mut files)?;
    if files.is_empty() {
        return Err(SourceError::new(
            CLIENT,
            path.display().to_string(),
            None,
            "the directory holds no .xsh session file",
        ));
    }
    let mut preview = SourcePreview::new(CLIENT, path.display().to_string());
    for (file, folders) in files {
        let bytes = super::read_file(CLIENT, &file)?;
        let one = from_bytes(
            file.display().to_string(),
            &session_name(&file),
            &folders,
            &bytes,
        )?;
        preview.absorb(one);
    }
    Ok(preview)
}

fn session_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Every `.xsh` file below `dir`, with the folders between `root` and it, in a
/// stable (sorted) order.
fn collect(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(PathBuf, Vec<String>)>,
) -> Result<(), SourceError> {
    let error = |reason: String| SourceError::new(CLIENT, dir.display().to_string(), None, reason);
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| error(e.to_string()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()
        .map_err(|e| error(e.to_string()))?;
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect(root, &entry, out)?;
        } else if entry
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xsh"))
        {
            let folders = entry
                .parent()
                .and_then(|parent| parent.strip_prefix(root).ok())
                .map(|relative| {
                    relative
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            out.push((entry, folders));
        }
    }
    Ok(())
}

/// Reads one session already in memory.
///
/// `name` is the session's name (the file name without `.xsh`) and `folders` the
/// group it is filed under, outermost first.
///
/// # Errors
///
/// Returns the encoding or syntax failure with the line, and a failure when the
/// file has no `[CONNECTION]` section.
pub fn from_bytes(
    origin: impl Into<String>,
    name: &str,
    folders: &[String],
    bytes: &[u8],
) -> Result<SourcePreview, SourceError> {
    let origin = origin.into();
    let text = super::decode(CLIENT, &origin, bytes)?;
    let sections = parse_ini(&text).map_err(|(line, reason)| {
        SourceError::new(CLIENT, &origin, Some(SourceLocation::Line(line)), reason)
    })?;
    let find = |wanted: &str| {
        sections
            .iter()
            .find(|section| section.name.eq_ignore_ascii_case(wanted))
    };
    let Some(connection) = find("CONNECTION") else {
        return Err(SourceError::new(
            CLIENT,
            &origin,
            None,
            "this is not an Xshell session: it has no [CONNECTION] section",
        ));
    };
    for section in &sections {
        if let Some(line) = section.malformed.first() {
            return Err(SourceError::new(
                CLIENT,
                &origin,
                Some(SourceLocation::Line(*line)),
                "the line is not a key=value setting",
            ));
        }
    }

    let mut preview = SourcePreview::new(CLIENT, &origin);
    let protocol_name = connection
        .get("Protocol")
        .unwrap_or("SSH")
        .to_ascii_uppercase();
    let protocol = match protocol_name.as_str() {
        "SSH" => ProtocolKind::Ssh,
        "TELNET" => ProtocolKind::Telnet,
        other => {
            preview.skip(SkippedSession::new(
                name,
                &origin,
                format!("Xshell {other} sessions are not supported"),
            ));
            return Ok(preview);
        }
    };

    let mut candidate = ImportCandidate::new(name, protocol, &origin);
    candidate.set_address(connection.get("Host"));
    if let Some(port) = connection.get("Port").filter(|port| !port.is_empty()) {
        let line = entry_line(connection, "Port");
        candidate.port = Some(super::parse_port(port).ok_or_else(|| {
            SourceError::new(
                CLIENT,
                &origin,
                Some(SourceLocation::Line(line)),
                format!("{port:?} is not a port number"),
            )
        })?);
    }
    candidate.set_group_segments(folders);

    if let Some(auth) = find("CONNECTION:AUTHENTICATION") {
        candidate.set_user(auth.get("UserName"));
        if protocol == ProtocolKind::Ssh
            && let Some(key) = auth.get("UserKey").filter(|key| !key.is_empty())
        {
            if looks_like_path(key) {
                candidate.set_identity_file(Some(key));
            } else {
                candidate.note(format!(
                    "the key {key:?} is in Xshell's key store; export it and choose the file after importing"
                ));
                preview.ignore("UserKey (Xshell key store)");
            }
        }
    }
    for section in &sections {
        for entry in &section.entries {
            if is_credential_name(&entry.key) && !entry.value.is_empty() {
                candidate.credential_dropped = true;
            }
        }
    }
    if let Some(proxy) = find("CONNECTION:PROXY").and_then(|section| section.get("Proxy"))
        && !proxy.is_empty()
    {
        preview.ignore("Proxy");
        candidate.note(format!("the proxy {proxy:?} was not imported"));
    }
    if let Some(tunnels) = find("CONNECTION:SSH:TUNNELING")
        && tunnels.get("Count").is_some_and(|count| count != "0")
    {
        preview.ignore("Tunneling (port forwarding)");
        candidate.note("port forwarding rules were not imported");
    }
    preview.push(candidate);
    Ok(preview)
}

fn entry_line(section: &IniSection, key: &str) -> usize {
    section
        .entries
        .iter()
        .find(|entry| entry.key.eq_ignore_ascii_case(key))
        .map_or(section.line, |entry| entry.line)
}

fn looks_like_path(key: &str) -> bool {
    key.contains('/') || key.contains('\\') || key.starts_with('~')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[SessionInfo]\r\nVersion=7.1\r\n[CONNECTION]\r\nHost=10.1.2.3\r\nPort=2222\r\nProtocol=SSH\r\n[CONNECTION:AUTHENTICATION]\r\nUserName=ops\r\nPassword=AAAAencrypted\r\nUserKey=id_rsa_2048\r\n[CONNECTION:PROXY]\r\nProxy=\r\n[TERMINAL]\r\nType=xterm\r\n";

    fn utf16(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn a_utf16_session_maps_its_fields_and_drops_the_password() {
        let preview = from_bytes(
            "db.xsh",
            "db",
            &["Prod".to_owned(), "Data".to_owned()],
            &utf16(SAMPLE),
        )
        .expect("parses");
        let [candidate] = preview.candidates() else {
            panic!("one candidate");
        };
        assert_eq!(candidate.name(), "db");
        assert_eq!(candidate.address(), Some("10.1.2.3"));
        assert_eq!(candidate.port(), Some(2222));
        assert_eq!(candidate.user(), Some("ops"));
        assert_eq!(
            candidate.group().map(ToString::to_string).as_deref(),
            Some("Prod/Data")
        );
        assert!(candidate.credential_dropped());
        assert!(candidate.identity_file().is_none());
        assert_eq!(candidate.notes().len(), 1);
        assert!(!format!("{preview:?}").contains("AAAAencrypted"));
    }

    #[test]
    fn a_utf8_session_is_read_too() {
        let preview = from_bytes("db.xsh", "db", &[], SAMPLE.as_bytes()).expect("parses");
        assert_eq!(preview.candidates().len(), 1);
    }

    #[test]
    fn an_unsupported_protocol_is_skipped_with_the_reason() {
        let text = "[CONNECTION]\nHost=h\nProtocol=RLOGIN\n";
        let preview = from_bytes("r.xsh", "r", &[], text.as_bytes()).expect("parses");
        assert!(preview.candidates().is_empty());
        assert!(preview.skipped()[0].reason().contains("RLOGIN"));
    }

    #[test]
    fn a_bad_port_is_refused_with_its_line() {
        let text = "[CONNECTION]\nHost=h\nPort=abc\n";
        let error = from_bytes("p.xsh", "p", &[], text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(3)));
    }

    #[test]
    fn a_file_without_a_connection_section_is_refused() {
        assert!(from_bytes("x.xsh", "x", &[], b"[TERMINAL]\nType=xterm\n").is_err());
    }
}
