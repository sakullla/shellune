//! A CSV file in Shellune's own column layout.
//!
//! The reader follows RFC 4180: fields are separated by commas, a field in double
//! quotes may hold commas, line breaks and doubled quotes (`""`), and records end
//! with CRLF or LF. The first record names the columns, in any order and any case;
//! only `host` is required. A file whose header has semicolons and no comma (what
//! a spreadsheet writes in locales that use the comma as decimal point) is read
//! with semicolons.
//!
//! A column whose name says it holds a password is never read. A column this
//! importer does not know is reported with the number of rows that fill it.

use std::path::Path;

use shellune_core::{GroupPath, ProtocolKind};

use super::text::is_credential_name;
use super::{
    ImportCandidate, ImportClient, SkippedSession, SourceError, SourceLocation, SourcePreview,
};

const CLIENT: ImportClient = ImportClient::Csv;

/// The columns this importer reads, with what each one means.
pub const CSV_COLUMNS: &[(&str, &str)] = &[
    (
        "name",
        "The name in the host list. Empty means the host column.",
    ),
    (
        "protocol",
        "ssh, rdp, vnc, telnet or serial. Empty means ssh.",
    ),
    (
        "host",
        "Required. The address to connect to; for serial, the device (COM3, /dev/ttyUSB0).",
    ),
    (
        "port",
        "The port. Empty means the protocol's default; for serial, the baud rate.",
    ),
    ("user", "The login user. Required for ssh."),
    (
        "group",
        "The group, with / between levels (Production/Web).",
    ),
    (
        "tags",
        "Labels separated by ; (shown in the preview; hosts do not store tags yet).",
    ),
    (
        "identity_file",
        "The private key file for ssh (~ is the home directory).",
    ),
];

/// A file to start from: the header and one example row per protocol.
pub const CSV_TEMPLATE: &str = "name,protocol,host,port,user,group,tags,identity_file\r\n\
web-1,ssh,10.0.0.5,22,deploy,Production/Web,web;nginx,~/.ssh/id_ed25519\r\n\
office-pc,rdp,192.168.1.20,3389,alice,Office,,\r\n\
lab-vnc,vnc,192.168.1.30,5900,,Lab,,\r\n\
core-switch,telnet,192.168.1.2,23,admin,Network,,\r\n\
console,serial,COM3,115200,,Lab,,\r\n";

/// Reads a CSV file.
///
/// # Errors
///
/// Returns the read, encoding or syntax failure with the line and column.
pub fn from_file(path: &Path) -> Result<SourcePreview, SourceError> {
    let bytes = super::read_file(CLIENT, path)?;
    from_bytes(path.display().to_string(), &bytes)
}

/// Reads CSV already in memory; `origin` names it in the preview.
///
/// # Errors
///
/// Returns the encoding failure, an unterminated quote, a row with more fields
/// than the header, a header without `host`, or a value that is not usable
/// (a port that is not a number, a group that cannot be a path), each with the
/// line and, for a value, the column.
pub fn from_bytes(origin: impl Into<String>, bytes: &[u8]) -> Result<SourcePreview, SourceError> {
    let origin = origin.into();
    let text = super::decode(CLIENT, &origin, bytes)?;
    let fail = |location: SourceLocation, reason: String| {
        SourceError::new(CLIENT, &origin, Some(location), reason)
    };
    let delimiter = {
        let header = text.lines().next().unwrap_or("");
        if !header.contains(',') && header.contains(';') {
            ';'
        } else {
            ','
        }
    };
    let records = parse_records(&text, delimiter)
        .map_err(|(line, reason)| fail(SourceLocation::Line(line), reason))?;
    let mut records = records.into_iter();
    let Some((_, header)) = records.next() else {
        return Err(fail(
            SourceLocation::Line(1),
            "the file is empty".to_owned(),
        ));
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Column {
        Name,
        Protocol,
        Host,
        Port,
        User,
        Group,
        Tags,
        Identity,
        Credential,
        Unknown,
    }
    let columns: Vec<(Column, String)> = header
        .iter()
        .map(|title| {
            let title = title.trim().trim_start_matches('\u{feff}').to_owned();
            let column = match title.to_ascii_lowercase().as_str() {
                "name" => Column::Name,
                "protocol" => Column::Protocol,
                "host" => Column::Host,
                "port" => Column::Port,
                "user" => Column::User,
                "group" => Column::Group,
                "tags" => Column::Tags,
                "identity_file" => Column::Identity,
                lower if is_credential_name(lower) => Column::Credential,
                _ => Column::Unknown,
            };
            (column, title)
        })
        .collect();
    if !columns.iter().any(|(column, _)| *column == Column::Host) {
        return Err(fail(
            SourceLocation::Line(1),
            "the header has no \"host\" column".to_owned(),
        ));
    }

    let mut preview = SourcePreview::new(CLIENT, &origin);
    for (line, fields) in records {
        if fields.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        if fields.len() > columns.len() {
            return Err(fail(
                SourceLocation::Field {
                    line,
                    column: columns.len() + 1,
                },
                format!(
                    "the row has {} fields but the header names {}",
                    fields.len(),
                    columns.len()
                ),
            ));
        }
        let value = |wanted: Column| {
            columns
                .iter()
                .position(|(column, _)| *column == wanted)
                .and_then(|index| fields.get(index))
                .map(|text| text.trim())
                .filter(|text| !text.is_empty())
        };
        let column_of = |wanted: Column| {
            columns
                .iter()
                .position(|(column, _)| *column == wanted)
                .map_or(1, |index| index + 1)
        };
        let host = value(Column::Host);
        let name = value(Column::Name).or(host).unwrap_or("").to_owned();
        let origin_text = format!("line {line}");
        let protocol_text = value(Column::Protocol).unwrap_or("ssh");
        let protocol = match protocol_text.to_ascii_lowercase().as_str() {
            "ssh" => ProtocolKind::Ssh,
            "rdp" => ProtocolKind::Rdp,
            "vnc" => ProtocolKind::Vnc,
            "telnet" => ProtocolKind::Telnet,
            "serial" => ProtocolKind::Serial,
            other => {
                preview.skip(SkippedSession::new(
                    name,
                    origin_text,
                    format!("the protocol {other:?} is not supported"),
                ));
                continue;
            }
        };
        let mut candidate = ImportCandidate::new(&name, protocol, origin_text);
        candidate.set_address(host);
        candidate.set_user(value(Column::User));
        if let Some(port) = value(Column::Port) {
            let location = SourceLocation::Field {
                line,
                column: column_of(Column::Port),
            };
            if protocol == ProtocolKind::Serial {
                candidate.baud = Some(
                    port.parse::<u32>()
                        .map_err(|_| fail(location, "the port is not a baud rate".to_owned()))?,
                );
            } else {
                candidate.port =
                    Some(super::parse_port(port).ok_or_else(|| {
                        fail(location, "the port is not a port number".to_owned())
                    })?);
            }
        }
        if let Some(group) = value(Column::Group) {
            let path = GroupPath::parse(group).map_err(|error| {
                fail(
                    SourceLocation::Field {
                        line,
                        column: column_of(Column::Group),
                    },
                    format!("the group is not a valid group path: {error}"),
                )
            })?;
            candidate.group = Some(path);
        }
        if let Some(tags) = value(Column::Tags) {
            candidate.tags = tags
                .split([';', ','])
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(str::to_owned)
                .collect();
            if !candidate.tags.is_empty() {
                preview.ignore("tags");
            }
        }
        if protocol == ProtocolKind::Ssh {
            candidate.set_identity_file(value(Column::Identity));
        }
        for (index, (column, title)) in columns.iter().enumerate() {
            let filled = fields
                .get(index)
                .is_some_and(|field| !field.trim().is_empty());
            match column {
                Column::Credential if filled => candidate.credential_dropped = true,
                Column::Unknown if filled => preview.ignore(title.clone()),
                _ => {}
            }
        }
        preview.push(candidate);
    }
    Ok(preview)
}

/// One CSV record and the line it starts on.
type Record = (usize, Vec<String>);

/// Splits CSV text into records, each with the line it starts on.
fn parse_records(text: &str, delimiter: char) -> Result<Vec<Record>, (usize, String)> {
    let mut records = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut line = 1;
    let mut record_line = 1;
    let mut quoted = false;
    let mut quote_line = 1;
    // Whether the current field started with a quote and its closing quote was read.
    let mut closed = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        any = true;
        if quoted {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => {
                    quoted = false;
                    closed = true;
                }
                '\n' => {
                    line += 1;
                    field.push('\n');
                }
                _ => field.push(ch),
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() && !closed => {
                quoted = true;
                quote_line = line;
            }
            '"' => {
                return Err((
                    line,
                    "a quote inside an unquoted field; put the field in quotes and double the quote".to_owned(),
                ));
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                fields.push(std::mem::take(&mut field));
                records.push((record_line, std::mem::take(&mut fields)));
                closed = false;
                line += 1;
                record_line = line;
            }
            c if c == delimiter => {
                fields.push(std::mem::take(&mut field));
                closed = false;
            }
            _ if closed => {
                return Err((line, "text after the closing quote of a field".to_owned()));
            }
            _ => field.push(ch),
        }
    }
    if quoted {
        return Err((quote_line, "a quoted field is not closed".to_owned()));
    }
    if any && (!field.is_empty() || !fields.is_empty() || closed) {
        fields.push(field);
        records.push((record_line, fields));
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_reads_back_as_five_hosts() {
        let preview = from_bytes("template.csv", CSV_TEMPLATE.as_bytes()).expect("parses");
        let protocols: Vec<ProtocolKind> = preview
            .candidates()
            .iter()
            .map(ImportCandidate::protocol)
            .collect();
        assert_eq!(
            protocols,
            [
                ProtocolKind::Ssh,
                ProtocolKind::Rdp,
                ProtocolKind::Vnc,
                ProtocolKind::Telnet,
                ProtocolKind::Serial
            ]
        );
        let web = &preview.candidates()[0];
        assert_eq!(web.target(), "deploy@10.0.0.5:22");
        assert_eq!(
            web.group().map(ToString::to_string).as_deref(),
            Some("Production/Web")
        );
        assert_eq!(web.tags(), ["web", "nginx"]);
        assert_eq!(web.identity_file(), Some("~/.ssh/id_ed25519"));
        assert_eq!(preview.candidates()[4].baud(), Some(115_200));
        assert!(
            preview
                .candidates()
                .iter()
                .all(ImportCandidate::is_importable)
        );
    }

    #[test]
    fn quoted_fields_hold_commas_quotes_and_line_breaks() {
        let text = "name,host,user,notes\r\n\"a, \"\"b\"\"\",h1,u,\"two\nlines\"\r\nc,h2,u,\r\n";
        let preview = from_bytes("q.csv", text.as_bytes()).expect("parses");
        assert_eq!(preview.candidates()[0].name(), "a, \"b\"");
        assert_eq!(preview.candidates()[1].origin(), "line 4");
        assert_eq!(preview.ignored_fields().get("notes"), Some(&1));
    }

    #[test]
    fn password_columns_are_never_read() {
        let text = "host,user,password\nh,u,hunter2\n";
        let preview = from_bytes("p.csv", text.as_bytes()).expect("parses");
        assert!(preview.candidates()[0].credential_dropped());
        assert!(!format!("{preview:?}").contains("hunter2"));
    }

    #[test]
    fn an_unclosed_quote_is_refused_with_the_line_it_opened_on() {
        let text = "host,user\nh,u\n\"h2,u\n";
        let error = from_bytes("bad.csv", text.as_bytes()).expect_err("refused");
        assert_eq!(error.location(), Some(&SourceLocation::Line(3)));
    }

    #[test]
    fn a_bad_port_names_the_line_and_column() {
        let text = "host,port,user\nh,99999,u\n";
        let error = from_bytes("bad.csv", text.as_bytes()).expect_err("refused");
        assert_eq!(
            error.location(),
            Some(&SourceLocation::Field { line: 2, column: 2 })
        );
    }

    #[test]
    fn a_row_with_too_many_fields_is_refused() {
        let text = "host,user\nh,u,extra\n";
        assert!(from_bytes("bad.csv", text.as_bytes()).is_err());
    }

    #[test]
    fn a_header_without_host_is_refused() {
        assert!(from_bytes("bad.csv", b"name,user\na,b\n").is_err());
    }

    #[test]
    fn semicolon_files_are_read() {
        let text = "\u{feff}host;user;port\nh;u;2200\n";
        let preview = from_bytes("s.csv", text.as_bytes()).expect("parses");
        assert_eq!(preview.candidates()[0].port(), Some(2200));
    }

    #[test]
    fn an_unknown_protocol_is_skipped() {
        let text = "host,protocol\nh,ftp\n";
        let preview = from_bytes("f.csv", text.as_bytes()).expect("parses");
        assert!(preview.candidates().is_empty());
        assert_eq!(preview.skipped().len(), 1);
    }
}
