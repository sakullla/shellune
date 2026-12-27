//! Xshell's session files (`.xsh`).
//!
//! A session is an INI file, usually UTF-16LE with a byte order mark and
//! sometimes UTF-8. The values used are `[CONNECTION] Host`, `Port` and
//! `Protocol`, and `[CONNECTION:AUTHENTICATION] UserName` and `UserKey`. Xshell
//! names its private keys by their name in its own key store rather than by a
//! path, so a key that does not look like a path is reported for the user to pick
//! again. A session directory is read recursively and every folder below it
//! becomes a group; folders that are links are not entered.

use std::path::Path;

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
    let files = super::walk::session_files(CLIENT, path, &|file, _| {
        file.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xsh"))
    })?;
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
                "the Port setting is not a port number",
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
