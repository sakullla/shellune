//! SecureCRT's sessions: the `Sessions` directory of `.ini` files, one such file,
//! or an XML export.
//!
//! A session `.ini` holds one setting per line, typed by its prefix:
//!
//! ```text
//! S:"Hostname"=10.0.0.1          a string
//! D:"[SSH2] Port"=00000016       a DWORD in hexadecimal
//! B:"..."=00000010               binary, continued on indented lines
//! Z:"..."=00000002               a list of strings, continued on indented lines
//! ```
//!
//! The values used are `Protocol Name`, `Hostname`, `Username`, the port of the
//! protocol (`[SSH2] Port` for SSH, `Port` for Telnet), `Identity Filename V2`,
//! and for a serial session `Com Port` and `Baud Rate`. Folders below the session
//! directory become groups (folders that are links are not entered);
//! `__FolderData__.ini` (folder metadata) and `Default.ini` (the template for new
//! sessions) are not sessions.
//!
//! A failure names the file, the line and, unless it holds a secret, the
//! setting; it never repeats the text of the line, which may be a saved
//! password.
//!
//! The XML export (`<VanDyke>`) keeps the same settings as `<string>` and
//! `<dword>` elements inside nested `<key>` elements, the folders and sessions
//! below the key named `Sessions`.

use std::path::Path;

use quick_xml::events::Event;
use shellune_core::ProtocolKind;

use super::text::{is_credential_name, line_of, setting_for_error};
use super::{
    ImportCandidate, ImportClient, SkippedSession, SourceError, SourceLocation, SourcePreview,
};

const CLIENT: ImportClient = ImportClient::SecureCrt;

/// One setting of a session, from either format.
#[derive(Clone, Debug)]
enum Setting {
    Text(String),
    Number(u32),
    /// A binary or list value, or a credential whose text is not kept.
    Other {
        set: bool,
    },
}

/// Reads a session directory, one session `.ini`, or an XML export.
///
/// # Errors
///
/// Returns the first file that could not be read, decoded or parsed, or a failure
/// when a directory holds no session.
pub fn from_path(path: &Path) -> Result<SourcePreview, SourceError> {
    if path.is_dir() {
        let files = super::walk::session_files(CLIENT, path, &|file, top_level| {
            let is_ini = file
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ini"));
            let stem = file_stem(file);
            is_ini
                && !stem.eq_ignore_ascii_case("__FolderData__")
                && !(top_level && stem.eq_ignore_ascii_case("Default"))
        })?;
        let mut preview = SourcePreview::new(CLIENT, path.display().to_string());
        if files.is_empty() {
            return Err(SourceError::new(
                CLIENT,
                path.display().to_string(),
                None,
                "the directory holds no SecureCRT session (.ini) file",
            ));
        }
        for (file, folders) in files {
            let bytes = super::read_file(CLIENT, &file)?;
            let name = file_stem(&file);
            preview.absorb(from_ini_bytes(
                file.display().to_string(),
                &name,
                &folders,
                &bytes,
            )?);
        }
        return Ok(preview);
    }
    let bytes = super::read_file(CLIENT, path)?;
    let is_xml = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"));
    if is_xml {
        from_xml_bytes(path.display().to_string(), &bytes)
    } else {
        from_ini_bytes(path.display().to_string(), &file_stem(path), &[], &bytes)
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Reads one session `.ini` already in memory.
///
/// `name` is the session's name (the file name without `.ini`) and `folders` the
/// group it is filed under, outermost first.
///
/// # Errors
///
/// Returns the encoding failure, or the first line that is not a SecureCRT
/// setting, with its line number.
pub fn from_ini_bytes(
    origin: impl Into<String>,
    name: &str,
    folders: &[String],
    bytes: &[u8],
) -> Result<SourcePreview, SourceError> {
    let origin = origin.into();
    let text = super::decode(CLIENT, &origin, bytes)?;
    let settings = parse_ini_settings(&text).map_err(|(line, reason)| {
        SourceError::new(CLIENT, &origin, Some(SourceLocation::Line(line)), reason)
    })?;
    let mut preview = SourcePreview::new(CLIENT, &origin);
    map_session(&mut preview, name, folders, &origin, &settings);
    Ok(preview)
}

fn parse_ini_settings(text: &str) -> Result<Vec<(String, Setting)>, (usize, String)> {
    let mut settings = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let raw = raw.trim_start_matches('\u{feff}');
        // Continuation lines of a binary or list value are indented.
        if raw.starts_with([' ', '\t']) || raw.trim().is_empty() {
            continue;
        }
        let trimmed = raw.trim_end();
        let mut chars = trimmed.chars();
        let kind = chars.next().unwrap_or(' ');
        let rest = chars.as_str();
        // The line itself is never quoted back: it may be a saved password.
        let not_a_setting = || {
            (
                line,
                "the line is not a SecureCRT setting (T:\"Name\"=value)".to_owned(),
            )
        };
        let Some(rest) = rest.strip_prefix(":\"") else {
            return Err(not_a_setting());
        };
        let Some((name, value)) = rest.split_once("\"=") else {
            return Err(not_a_setting());
        };
        let setting = match kind {
            'S' => {
                if is_credential_name(name) {
                    Setting::Other {
                        set: !value.is_empty(),
                    }
                } else {
                    Setting::Text(value.to_owned())
                }
            }
            'D' => Setting::Number(u32::from_str_radix(value.trim(), 16).map_err(|_| {
                (
                    line,
                    format!(
                        "the value of {} is not a hexadecimal number",
                        setting_for_error(name)
                    ),
                )
            })?),
            'B' | 'Z' => Setting::Other {
                set: u32::from_str_radix(value.trim(), 16).is_ok_and(|count| count > 0),
            },
            _ => {
                return Err((
                    line,
                    "the setting type is not one of S, D, B or Z".to_owned(),
                ));
            }
        };
        settings.push((name.to_owned(), setting));
    }
    Ok(settings)
}

/// Reads an XML export already in memory.
///
/// # Errors
///
/// Returns the encoding or XML failure with the line, and a failure when the
/// export has no `Sessions` key.
pub fn from_xml_bytes(
    origin: impl Into<String>,
    bytes: &[u8],
) -> Result<SourcePreview, SourceError> {
    let origin = origin.into();
    let text = super::decode(CLIENT, &origin, bytes)?;
    let fail_at = |position: u64, reason: String| {
        let end = usize::try_from(position)
            .unwrap_or(usize::MAX)
            .min(text.len());
        let prefix = text.get(..end).unwrap_or(&text);
        SourceError::new(
            CLIENT,
            &origin,
            Some(SourceLocation::Line(line_of(prefix))),
            reason,
        )
    };

    struct Frame {
        name: String,
        settings: Vec<(String, Setting)>,
    }
    struct Value {
        kind: String,
        name: String,
        text: String,
    }

    let mut reader = quick_xml::Reader::from_str(&text);
    let mut stack: Vec<Frame> = Vec::new();
    let mut value: Option<Value> = None;
    let mut seen_root = false;
    let mut seen_sessions = false;
    let mut preview = SourcePreview::new(CLIENT, &origin);

    loop {
        let position = reader.buffer_position();
        let event = reader
            .read_event()
            .map_err(|error| fail_at(reader.error_position(), error.to_string()))?;
        match &event {
            Event::Start(start) | Event::Empty(start) => {
                let is_empty = matches!(event, Event::Empty(_));
                let tag = String::from_utf8_lossy(start.name().as_ref()).into_owned();
                let name = start
                    .try_get_attribute("name")
                    .map_err(|error| fail_at(position, error.to_string()))?
                    .map(|attribute| {
                        attribute
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|text| text.into_owned())
                    })
                    .transpose()
                    .map_err(|error| fail_at(position, error.to_string()))?
                    .unwrap_or_default();
                if !seen_root {
                    if tag != "VanDyke" {
                        return Err(fail_at(
                            position,
                            "this is not a SecureCRT export: the root element is not <VanDyke>"
                                .to_owned(),
                        ));
                    }
                    seen_root = true;
                    continue;
                }
                match tag.as_str() {
                    "key" => {
                        if is_empty {
                            continue;
                        }
                        stack.push(Frame {
                            name,
                            settings: Vec::new(),
                        });
                    }
                    "string" | "dword" | "binary" | "array" => {
                        let entry = Value {
                            kind: tag,
                            name,
                            text: String::new(),
                        };
                        if is_empty {
                            if let Some(frame) = stack.last_mut() {
                                frame
                                    .settings
                                    .push(finish_value(&entry, position, &fail_at)?);
                            }
                        } else {
                            value = Some(entry);
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(content) => {
                if let Some(value) = value.as_mut() {
                    // The text of a value is never quoted back: it may be a
                    // saved password.
                    let decoded = content.xml10_content().map_err(|_| {
                        fail_at(
                            position,
                            format!(
                                "the value of {} is not valid XML text",
                                setting_for_error(&value.name)
                            ),
                        )
                    })?;
                    value.text.push_str(&decoded);
                }
            }
            Event::CData(content) => {
                if let Some(value) = value.as_mut() {
                    value
                        .text
                        .push_str(&String::from_utf8_lossy(content.as_ref()));
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(value) = value.as_mut() {
                    // As above, the reference itself is not quoted back.
                    let bad_reference = || {
                        fail_at(
                            position,
                            format!(
                                "the value of {} holds a reference (&...;) that is not valid",
                                setting_for_error(&value.name)
                            ),
                        )
                    };
                    let resolved =
                        match reference.resolve_char_ref().map_err(|_| bad_reference())? {
                            Some(ch) => ch.to_string(),
                            None => {
                                let name = reference.decode().map_err(|_| bad_reference())?;
                                quick_xml::escape::resolve_predefined_entity(&name)
                                    .ok_or_else(bad_reference)?
                                    .to_owned()
                            }
                        };
                    value.text.push_str(&resolved);
                }
            }
            Event::End(end) => {
                let tag = String::from_utf8_lossy(end.name().as_ref()).into_owned();
                match tag.as_str() {
                    "key" => {
                        let Some(frame) = stack.pop() else {
                            continue;
                        };
                        // The path of keys from the one named "Sessions" down.
                        let sessions_at = stack
                            .iter()
                            .position(|frame| frame.name.eq_ignore_ascii_case("Sessions"));
                        if frame.name.eq_ignore_ascii_case("Sessions") {
                            seen_sessions = true;
                        }
                        let Some(at) = sessions_at else {
                            continue;
                        };
                        let is_session = frame.settings.iter().any(|(name, _)| {
                            name.eq_ignore_ascii_case("Hostname")
                                || name.eq_ignore_ascii_case("Protocol Name")
                        });
                        if !is_session || frame.name.eq_ignore_ascii_case("__FolderData__") {
                            continue;
                        }
                        let folders: Vec<String> = stack[at + 1..]
                            .iter()
                            .map(|frame| frame.name.clone())
                            .collect();
                        if folders.is_empty() && frame.name.eq_ignore_ascii_case("Default") {
                            continue;
                        }
                        let mut location = folders.clone();
                        location.push(frame.name.clone());
                        let session_origin = format!("{origin} › Sessions/{}", location.join("/"));
                        map_session(
                            &mut preview,
                            &frame.name,
                            &folders,
                            &session_origin,
                            &frame.settings,
                        );
                    }
                    "string" | "dword" | "binary" | "array" => {
                        if let Some(entry) = value.take()
                            && let Some(frame) = stack.last_mut()
                        {
                            frame
                                .settings
                                .push(finish_value(&entry, position, &fail_at)?);
                        }
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !seen_root {
        return Err(SourceError::new(
            CLIENT,
            &origin,
            None,
            "this is not a SecureCRT export: it has no <VanDyke> element",
        ));
    }
    if !seen_sessions {
        return Err(SourceError::new(
            CLIENT,
            &origin,
            None,
            "the export holds no Sessions key",
        ));
    }
    return Ok(preview);

    fn finish_value(
        entry: &Value,
        position: u64,
        fail_at: &dyn Fn(u64, String) -> SourceError,
    ) -> Result<(String, Setting), SourceError> {
        let text = entry.text.trim();
        let setting = match entry.kind.as_str() {
            "string" if is_credential_name(&entry.name) => Setting::Other {
                set: !text.is_empty(),
            },
            "string" => Setting::Text(entry.text.clone()),
            "dword" => {
                let number = text
                    .parse::<u32>()
                    .or_else(|_| u32::from_str_radix(text.trim_start_matches("0x"), 16))
                    .map_err(|_| {
                        fail_at(
                            position,
                            format!(
                                "the value of {} is not a number",
                                setting_for_error(&entry.name)
                            ),
                        )
                    })?;
                Setting::Number(number)
            }
            _ => Setting::Other {
                set: !text.is_empty(),
            },
        };
        Ok((entry.name.clone(), setting))
    }
}

fn text_of<'a>(settings: &'a [(String, Setting)], name: &str) -> Option<&'a str> {
    settings
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, setting)| match setting {
            Setting::Text(text) => Some(text.trim()).filter(|text| !text.is_empty()),
            _ => None,
        })
}

fn number_of(settings: &[(String, Setting)], name: &str) -> Option<u32> {
    settings
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, setting)| match setting {
            Setting::Number(number) => Some(*number),
            _ => None,
        })
}

fn map_session(
    preview: &mut SourcePreview,
    name: &str,
    folders: &[String],
    origin: &str,
    settings: &[(String, Setting)],
) {
    let protocol_name = text_of(settings, "Protocol Name").unwrap_or("SSH2");
    let protocol = match protocol_name.to_ascii_lowercase().as_str() {
        "ssh2" => ProtocolKind::Ssh,
        "telnet" => ProtocolKind::Telnet,
        "serial" => ProtocolKind::Serial,
        _ => {
            preview.skip(SkippedSession::new(
                name,
                origin,
                format!("SecureCRT {protocol_name} sessions are not supported"),
            ));
            return;
        }
    };
    let mut candidate = ImportCandidate::new(name, protocol, origin);
    candidate.set_group_segments(folders);
    match protocol {
        ProtocolKind::Serial => {
            candidate.set_address(text_of(settings, "Com Port"));
            candidate.baud = number_of(settings, "Baud Rate").filter(|baud| *baud > 0);
        }
        _ => {
            candidate.set_address(text_of(settings, "Hostname"));
            candidate.set_user(text_of(settings, "Username"));
            let port_key = if protocol == ProtocolKind::Ssh {
                "[SSH2] Port"
            } else {
                "Port"
            };
            candidate.port = number_of(settings, port_key)
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port != 0);
            if protocol == ProtocolKind::Ssh {
                let identity = text_of(settings, "Identity Filename V2")
                    .or_else(|| text_of(settings, "Identity Filename"));
                if let Some(identity) = identity {
                    candidate.set_identity_file(Some(&identity_path(identity)));
                }
            }
        }
    }
    for (key, setting) in settings {
        if is_credential_name(key) && matches!(setting, Setting::Other { set: true }) {
            candidate.credential_dropped = true;
        }
    }
    if let Some(firewall) = text_of(settings, "Firewall Name")
        && !firewall.eq_ignore_ascii_case("None")
    {
        preview.ignore("Firewall Name (proxy)");
        candidate.note(format!("the firewall/proxy {firewall:?} was not imported"));
    }
    let forwards = settings.iter().any(|(key, setting)| {
        key.eq_ignore_ascii_case("Port Forward Table V2")
            && matches!(setting, Setting::Other { set: true })
    });
    if forwards {
        preview.ignore("Port Forward Table V2 (port forwarding)");
        candidate.note("port forwarding rules were not imported");
    }
    preview.push(candidate);
}

/// The private key a SecureCRT identity setting names.
///
/// SecureCRT stores the public half (`key.pub`) and may append `::rawkey` or a
/// similar tag; the private key is the same path without either.
fn identity_path(setting: &str) -> String {
    let path = setting.split("::").next().unwrap_or(setting).trim();
    path.strip_suffix(".pub").unwrap_or(path).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INI: &str = "S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=db.example.com\r\nS:\"Username\"=dba\r\nD:\"[SSH2] Port\"=00000016\r\nS:\"Identity Filename V2\"=C:\\keys\\db.pub::rawkey\r\nS:\"Password V2\"=02:deadbeef\r\nS:\"Firewall Name\"=None\r\nB:\"Normal Font v2\"=00000060\r\n 14 00 00 00 00 00 00 00\r\nZ:\"Port Forward Table V2\"=00000000\r\nZ:\"Description\"=00000001\r\n line one\r\n";

    #[test]
    fn an_ini_session_maps_its_fields() {
        let preview =
            from_ini_bytes("db.ini", "db", &["Prod".to_owned()], INI.as_bytes()).expect("parses");
        let [db] = preview.candidates() else {
            panic!("one candidate");
        };
        assert_eq!(db.target(), "dba@db.example.com:22");
        assert_eq!(db.identity_file(), Some(r"C:\keys\db"));
        assert_eq!(db.group().map(ToString::to_string).as_deref(), Some("Prod"));
        assert!(db.credential_dropped());
        assert!(db.notes().is_empty());
        assert!(!format!("{preview:?}").contains("deadbeef"));
    }

    #[test]
    fn a_telnet_session_reads_the_plain_port() {
        let text = "S:\"Protocol Name\"=Telnet\nS:\"Hostname\"=sw1\nD:\"Port\"=00000017\n";
        let preview = from_ini_bytes("sw1.ini", "sw1", &[], text.as_bytes()).expect("parses");
        assert_eq!(preview.candidates()[0].protocol(), ProtocolKind::Telnet);
        assert_eq!(preview.candidates()[0].port(), Some(23));
    }

    #[test]
    fn an_rlogin_session_is_skipped() {
        let text = "S:\"Protocol Name\"=RLogin\nS:\"Hostname\"=old\n";
        let preview = from_ini_bytes("old.ini", "old", &[], text.as_bytes()).expect("parses");
        assert!(preview.candidates().is_empty());
        assert!(preview.skipped()[0].reason().contains("RLogin"));
    }

    #[test]
    fn a_line_that_is_not_a_setting_is_refused_with_its_line() {
        let text = "S:\"Hostname\"=a\nthis is not a setting\n";
        let error = from_ini_bytes("x.ini", "x", &[], text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(2)));
    }

    #[test]
    fn a_broken_line_is_refused_without_repeating_its_text() {
        for line in [
            "S:Password V2=02:hunter2",
            "S:\"Password V2\":02:hunter2",
            "Q:\"Password V2\"=02:hunter2",
            "D:\"Password V2\"=hunter2",
        ] {
            let text = format!("S:\"Hostname\"=a\n{line}\n");
            let error = from_ini_bytes("x.ini", "x", &[], text.as_bytes()).expect_err("refused");
            assert_eq!(error.location(), Some(&SourceLocation::Line(2)), "{line}");
            let shown = error.to_string();
            assert!(!shown.contains("hunter2"), "{shown}");
            assert!(!shown.contains("Password V2"), "{shown}");
        }
        let xml = "<VanDyke><key name=\"Sessions\"><key name=\"a\">\n<string name=\"Password V2\">02:&hunter2;</string>\n</key></key></VanDyke>";
        let error = from_xml_bytes("x.xml", xml.as_bytes()).expect_err("refused");
        let shown = error.to_string();
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("Password V2"), "{shown}");
    }

    #[test]
    fn a_bad_dword_is_refused_with_its_line() {
        let text = "S:\"Hostname\"=a\nD:\"[SSH2] Port\"=zz\n";
        let error = from_ini_bytes("x.ini", "x", &[], text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(2)));
    }

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<VanDyke version="3.0">
  <key name="Sessions">
    <key name="Default">
      <string name="Protocol Name">SSH2</string>
      <string name="Hostname"></string>
    </key>
    <key name="Prod">
      <key name="__FolderData__">
        <string name="Folder List"/>
      </key>
      <key name="web &amp; api">
        <string name="Protocol Name">SSH2</string>
        <string name="Hostname">web.example.com</string>
        <string name="Username">deploy</string>
        <dword name="[SSH2] Port">2222</dword>
        <string name="Password V2">02:secretbytes</string>
      </key>
      <key name="console">
        <string name="Protocol Name">Serial</string>
        <string name="Com Port">COM4</string>
        <dword name="Baud Rate">9600</dword>
      </key>
    </key>
    <key name="raw">
      <string name="Protocol Name">Raw</string>
      <string name="Hostname">x</string>
    </key>
  </key>
</VanDyke>
"#;

    #[test]
    fn an_xml_export_maps_folders_and_sessions() {
        let preview = from_xml_bytes("export.xml", XML.as_bytes()).expect("parses");
        let names: Vec<&str> = preview
            .candidates()
            .iter()
            .map(ImportCandidate::name)
            .collect();
        assert_eq!(names, ["web & api", "console"]);
        let web = &preview.candidates()[0];
        assert_eq!(web.target(), "deploy@web.example.com:2222");
        assert_eq!(
            web.group().map(ToString::to_string).as_deref(),
            Some("Prod")
        );
        assert!(web.credential_dropped());
        let console = &preview.candidates()[1];
        assert_eq!(console.address(), Some("COM4"));
        assert_eq!(console.baud(), Some(9600));
        assert_eq!(preview.skipped().len(), 1);
        assert!(!format!("{preview:?}").contains("secretbytes"));
    }

    #[test]
    fn broken_xml_is_refused_with_its_line() {
        let text = "<VanDyke>\n<key name=\"Sessions\">\n<key name=\"a\">\n</VanDyke>\n";
        let error = from_xml_bytes("bad.xml", text.as_bytes()).expect_err("refused");
        assert!(matches!(error.location(), Some(SourceLocation::Line(_))));
    }

    #[test]
    fn xml_of_another_program_is_refused() {
        let text = "<?xml version=\"1.0\"?>\n<settings><a/></settings>\n";
        let error = from_xml_bytes("other.xml", text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(2)));
    }
}
