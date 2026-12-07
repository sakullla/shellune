//! MobaXterm's bookmarks: a `.mxtsessions` export or `MobaXterm.ini`.
//!
//! Sessions live in the `[Bookmarks]` and `[Bookmarks_N]` sections. Each section
//! names its folder in `SubRep` (backslash separated), which becomes the group,
//! and every other key is a session:
//!
//! ```text
//! name=#icon#type%field1%field2%...#terminal settings#...
//! ```
//!
//! The session type is the first `%` field, in the order of MobaXterm's session
//! dialog: 0 SSH, 1 Telnet, 2 Rsh, 3 Xdmcp, 4 RDP, 5 VNC, 6 FTP, 7 SFTP, 8 Serial,
//! 9 File, 10 Shell, 11 Browser, 12 Mosh, 13 AWS S3, 14 WSL. For the network types
//! fields 1-3 are host, port and user; an SSH session keeps its private key in
//! field 14, with `_ProfileDir_` standing for the home directory. Saved passwords
//! live in a separate `[Passwords]` section, which is never read.

use std::path::Path;

use shellune_core::{MAX_SERIAL_BAUD, MIN_SERIAL_BAUD, ProtocolKind};

use super::text::parse_ini;
use super::{
    ImportCandidate, ImportClient, SkippedSession, SourceError, SourceLocation, SourcePreview,
};

const CLIENT: ImportClient = ImportClient::MobaXterm;

/// Reads a `.mxtsessions` or `MobaXterm.ini` file.
///
/// # Errors
///
/// Returns the read, encoding or syntax failure with the line.
pub fn from_file(path: &Path) -> Result<SourcePreview, SourceError> {
    let bytes = super::read_file(CLIENT, path)?;
    from_bytes(path.display().to_string(), &bytes)
}

/// Reads a bookmarks file already in memory; `origin` names it in the preview.
///
/// # Errors
///
/// Returns the encoding or syntax failure with the line, and a failure when the
/// file has no `[Bookmarks]` section.
pub fn from_bytes(origin: impl Into<String>, bytes: &[u8]) -> Result<SourcePreview, SourceError> {
    let origin = origin.into();
    let text = super::decode(CLIENT, &origin, bytes)?;
    let sections = parse_ini(&text).map_err(|(line, reason)| {
        SourceError::new(CLIENT, &origin, Some(SourceLocation::Line(line)), reason)
    })?;
    let bookmarks: Vec<_> = sections
        .iter()
        .filter(|section| is_bookmarks(&section.name))
        .collect();
    if bookmarks.is_empty() {
        return Err(SourceError::new(
            CLIENT,
            &origin,
            None,
            "this is not a MobaXterm sessions file: it has no [Bookmarks] section",
        ));
    }

    let mut preview = SourcePreview::new(CLIENT, &origin);
    for section in bookmarks {
        if let Some(line) = section.malformed.first() {
            return Err(SourceError::new(
                CLIENT,
                &origin,
                Some(SourceLocation::Line(*line)),
                "the line is not a name=value bookmark",
            ));
        }
        let folders: Vec<String> = section
            .get("SubRep")
            .unwrap_or("")
            .split('\\')
            .map(str::to_owned)
            .collect();
        for entry in &section.entries {
            if entry.key.eq_ignore_ascii_case("SubRep") || entry.key.eq_ignore_ascii_case("ImgNum")
            {
                continue;
            }
            let location = format!("[{}] line {}", section.name, entry.line);
            let fail = |reason: String| {
                SourceError::new(
                    CLIENT,
                    &origin,
                    Some(SourceLocation::Line(entry.line)),
                    reason,
                )
            };
            let parts: Vec<&str> = entry.value.split('#').collect();
            if parts.len() < 3 || !parts[0].is_empty() {
                return Err(fail(format!(
                    "the bookmark {:?} is not in MobaXterm's #icon#settings# form",
                    entry.key
                )));
            }
            let fields: Vec<&str> = parts[2].split('%').collect();
            let field = |index: usize| fields.get(index).map(|text| text.trim()).unwrap_or("");
            let Ok(kind) = field(0).parse::<u32>() else {
                return Err(fail(format!(
                    "the bookmark {:?} has no session type",
                    entry.key
                )));
            };
            let protocol = match kind {
                0 => ProtocolKind::Ssh,
                1 => ProtocolKind::Telnet,
                4 => ProtocolKind::Rdp,
                5 => ProtocolKind::Vnc,
                8 => ProtocolKind::Serial,
                other => {
                    preview.skip(SkippedSession::new(
                        &entry.key,
                        location,
                        format!("MobaXterm {} sessions are not supported", type_name(other)),
                    ));
                    continue;
                }
            };
            let mut candidate = ImportCandidate::new(&entry.key, protocol, location.clone());
            candidate.set_group_segments(&folders);
            if protocol == ProtocolKind::Serial {
                match serial_device(&fields) {
                    Some(device) => candidate.set_address(Some(&device)),
                    None => {
                        preview.skip(SkippedSession::new(
                            &entry.key,
                            location,
                            "the serial port of this session could not be read",
                        ));
                        continue;
                    }
                }
                candidate.baud = fields[1..]
                    .iter()
                    .filter_map(|text| text.trim().parse::<u32>().ok())
                    .find(|baud| COMMON_BAUDS.contains(baud))
                    .filter(|baud| (MIN_SERIAL_BAUD..=MAX_SERIAL_BAUD).contains(baud));
                preview.push(candidate);
                continue;
            }

            candidate.set_address(Some(field(1)));
            let port = field(2);
            if !port.is_empty() && port != "-1" {
                candidate.port = Some(
                    super::parse_port(port)
                        .ok_or_else(|| fail("the port field is not a port number".to_owned()))?,
                );
            }
            if protocol != ProtocolKind::Vnc {
                candidate.set_user(Some(field(3)));
            }
            if protocol == ProtocolKind::Ssh {
                let key = field(14);
                if !key.is_empty() {
                    candidate.set_identity_file(Some(&expand_key_path(key)));
                    if key.contains("_CurrentDrive_") {
                        candidate.note(
                            "the key path is relative to MobaXterm's drive; check it after importing",
                        );
                    }
                }
                let gateway = field(8);
                if !gateway.is_empty() {
                    preview.ignore("SSH gateway (jump host)");
                    candidate.note(format!("the jump host {gateway:?} was not imported"));
                }
                if !field(7).is_empty() {
                    preview.ignore("Execute command");
                    candidate.note("the command run after login was not imported");
                }
            }
            preview.push(candidate);
        }
    }
    Ok(preview)
}

fn is_bookmarks(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "bookmarks"
        || lower
            .strip_prefix("bookmarks_")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

fn type_name(kind: u32) -> String {
    match kind {
        2 => "Rsh".to_owned(),
        3 => "XDMCP".to_owned(),
        6 => "FTP".to_owned(),
        7 => "SFTP".to_owned(),
        9 => "File".to_owned(),
        10 => "Shell".to_owned(),
        11 => "Browser".to_owned(),
        12 => "Mosh".to_owned(),
        13 => "AWS S3".to_owned(),
        14 => "WSL".to_owned(),
        other => format!("type {other}"),
    }
}

/// Line speeds a serial dialog offers; used to tell the speed field from the
/// other numbers of a serial bookmark.
const COMMON_BAUDS: &[u32] = &[
    110, 300, 600, 1200, 2400, 4800, 9600, 14_400, 19_200, 38_400, 57_600, 115_200, 128_000,
    230_400, 256_000, 460_800, 921_600, 1_000_000, 1_500_000, 2_000_000, 3_000_000,
];

/// The port a serial bookmark names: a `COMn` (MobaXterm adds the device
/// description after it) or a `/dev/` path.
fn serial_device(fields: &[&str]) -> Option<String> {
    fields.iter().skip(1).find_map(|field| {
        let first = field.split_whitespace().next()?;
        let upper = first.to_ascii_uppercase();
        let is_com = upper
            .strip_prefix("COM")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()));
        (is_com || first.starts_with("/dev/")).then(|| first.to_owned())
    })
}

fn expand_key_path(key: &str) -> String {
    match key.strip_prefix("_ProfileDir_") {
        Some(rest) => format!("~{rest}"),
        None => key.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[Bookmarks]\r\nSubRep=\r\nImgNum=42\r\nweb=#109#0%10.0.0.5%22%deploy%%-1%-1%%%%%0%0%0%_ProfileDir_\\.ssh\\id_ed25519%%-1%0%0%0%%1080%%0%0%1#MobaFont%10%0%0%-1%15%236,236,236%30,30,30%180,180,192%0%-1%0%%xterm%-1%-1%_Std_Colors_0_%80%24%0%1%-1%<none>%%0%1%-1#0# #-1\r\n\r\n[Bookmarks_1]\r\nSubRep=Prod\\Windows\r\nImgNum=41\r\ndesk=#91#4%10.0.0.9%3390%admin%%-1%0%0%0%-1%0%0%-1%%%%%0%%%#MobaFont%10#0# #-1\r\nvnc=#128#5%10.0.0.10%5901%%%-1%0#MobaFont#0# #-1\r\nftp=#130#6%files.example%21%anon#MobaFont#0# #-1\r\nsw=#98#1%10.0.0.2%23%%%#MobaFont#0# #-1\r\n\r\n[Passwords]\r\nssh22:deploy@10.0.0.5=_@encrypted@_\r\n";

    #[test]
    fn bookmarks_map_types_fields_and_folders() {
        let preview = from_bytes("sessions.mxtsessions", SAMPLE.as_bytes()).expect("parses");
        let names: Vec<&str> = preview
            .candidates()
            .iter()
            .map(ImportCandidate::name)
            .collect();
        assert_eq!(names, ["web", "desk", "vnc", "sw"]);

        let web = &preview.candidates()[0];
        assert_eq!(web.protocol(), ProtocolKind::Ssh);
        assert_eq!(web.target(), "deploy@10.0.0.5:22");
        assert_eq!(web.identity_file(), Some(r"~\.ssh\id_ed25519"));
        assert!(web.group().is_none());

        let desk = &preview.candidates()[1];
        assert_eq!(desk.protocol(), ProtocolKind::Rdp);
        assert_eq!(desk.port(), Some(3390));
        assert_eq!(desk.user(), Some("admin"));
        assert_eq!(
            desk.group().map(ToString::to_string).as_deref(),
            Some("Prod/Windows")
        );

        assert_eq!(preview.candidates()[2].protocol(), ProtocolKind::Vnc);
        assert_eq!(preview.candidates()[3].protocol(), ProtocolKind::Telnet);

        assert_eq!(preview.skipped().len(), 1);
        assert!(preview.skipped()[0].reason().contains("FTP"));
        assert!(!format!("{preview:?}").contains("encrypted"));
    }

    #[test]
    fn a_serial_bookmark_finds_its_port_and_speed() {
        let text = "[Bookmarks]\nSubRep=Lab\nconsole=#131#8%-1%115200%3%0%0%1%2%COM3  (USB Serial Port)%0#MobaFont#0# #-1\n";
        let preview = from_bytes("s.ini", text.as_bytes()).expect("parses");
        let [console] = preview.candidates() else {
            panic!("one candidate");
        };
        assert_eq!(console.protocol(), ProtocolKind::Serial);
        assert_eq!(console.address(), Some("COM3"));
        assert_eq!(console.baud(), Some(115_200));
    }

    #[test]
    fn a_malformed_bookmark_is_refused_with_its_line() {
        let text = "[Bookmarks]\nSubRep=\nbroken=not a session\n";
        let error = from_bytes("b.ini", text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(3)));
    }

    #[test]
    fn a_file_without_bookmarks_is_refused() {
        assert!(from_bytes("m.ini", b"[Misc]\na=1\n").is_err());
    }
}
