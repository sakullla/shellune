//! Finds the start of a transfer in a terminal's output.
//!
//! A transfer starts only on a complete handshake: a ZMODEM hex header whose CRC checks
//! and whose type is `ZRQINIT` (the remote end runs `sz`) or `ZRINIT` (it runs `rz`), or
//! a whole trzsz magic line `::TRZSZ:TRANSFER:<R|S|D>:<version>[:<id>]` ended by CR or
//! LF. Ordinary output and random binary never pass those checks.
//!
//! Output is passed on as it arrives. Only a chunk ending in what is very likely the
//! start of a handshake (`**` ZDLE …, or `::TRZSZ:` …) is held back until the next
//! chunk decides; a shorter possible start is passed on and remembered, so a handshake
//! split across chunks is still found.

use crate::zmodem::frame::{Parsed, kind, parse_hex_digits};
use crate::{Direction, Protocol, TRZSZ_MAGIC_PREFIX, ZMODEM_HEX_PREFIX};

/// Passed-on bytes remembered to find a handshake that began in an earlier chunk.
const LOOKBACK: usize = 128;
/// The longest trzsz magic line accepted.
const MAX_TRZSZ_LINE: usize = 128;

/// A detected trzsz handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrzszHandshake {
    /// `R` (upload files), `D` (upload a directory) or `S` (download).
    pub mode: char,
    /// The remote `trz`/`tsz` version.
    pub version: String,
    /// The handshake's unique id, when the remote end sent one.
    pub unique_id: Option<String>,
    /// The remote end runs on Windows, which ends lines with `!` and LF.
    pub remote_windows: bool,
}

/// A detected transfer start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handshake {
    pub protocol: Protocol,
    pub direction: Direction,
    /// Set for a trzsz handshake.
    pub trzsz: Option<TrzszHandshake>,
    /// The handshake and every byte after it in the chunk: hand them to
    /// [`crate::InbandSession::start`].
    pub bytes: Vec<u8>,
}

/// What a chunk of output became.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// Bytes for the terminal, in order before the handshake (if any).
    pub output: Vec<u8>,
    pub handshake: Option<Handshake>,
}

/// Scans a pane's output for transfer handshakes.
#[derive(Debug, Default)]
pub struct Detector {
    lookback: Vec<u8>,
    held: Vec<u8>,
    last_trzsz_id: Option<String>,
}

enum Match {
    No,
    /// Every byte so far fits; `strong` when it is unlikely to be ordinary output.
    Partial {
        strong: bool,
    },
    Full {
        len: usize,
        direction: Direction,
        trzsz: Option<TrzszHandshake>,
    },
}

impl Detector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes held back because they may begin a handshake.
    pub fn pending(&self) -> usize {
        self.held.len()
    }

    /// Releases held-back bytes as output. Call it when no more output arrived for a
    /// moment, so a line that only looked like a handshake start is not kept hidden.
    pub fn flush(&mut self) -> Vec<u8> {
        let held = std::mem::take(&mut self.held);
        self.remember(&held);
        held
    }

    /// Scans the next chunk of output.
    pub fn feed(&mut self, chunk: &[u8]) -> Scan {
        let base = self.lookback.len();
        let mut data = std::mem::take(&mut self.lookback);
        data.append(&mut self.held);
        data.extend_from_slice(chunk);
        let mut hold_from = None;
        for start in 0..data.len() {
            let found = match data[start] {
                b'*' => match_zmodem(&data[start..]),
                b':' => match_trzsz(&data[start..]),
                _ => continue,
            };
            match found {
                Match::No => {}
                Match::Partial { strong } => {
                    // What was passed on before stays passed on; the rest waits.
                    if strong && hold_from.is_none() && start + LOOKBACK >= base {
                        hold_from = Some(start.max(base));
                    }
                }
                Match::Full {
                    len,
                    direction,
                    trzsz,
                } => {
                    // Already passed on in an earlier chunk (a repeated trzsz line).
                    if start + len <= base {
                        continue;
                    }
                    if let Some(trzsz) = &trzsz {
                        if trzsz.unique_id.is_some() && trzsz.unique_id == self.last_trzsz_id {
                            continue;
                        }
                        self.last_trzsz_id = trzsz.unique_id.clone();
                    }
                    let output = data[base.min(start)..start].to_vec();
                    let protocol = if trzsz.is_some() {
                        Protocol::Trzsz
                    } else {
                        Protocol::Zmodem
                    };
                    let bytes = data.split_off(start);
                    return Scan {
                        output,
                        handshake: Some(Handshake {
                            protocol,
                            direction,
                            trzsz,
                            bytes,
                        }),
                    };
                }
            }
        }
        let release = hold_from.unwrap_or(data.len());
        self.held = data.split_off(release);
        let output = data[base..].to_vec();
        self.lookback = data;
        self.trim_lookback();
        Scan {
            output,
            handshake: None,
        }
    }

    fn remember(&mut self, bytes: &[u8]) {
        self.lookback.extend_from_slice(bytes);
        self.trim_lookback();
    }

    fn trim_lookback(&mut self) {
        if self.lookback.len() > LOOKBACK {
            self.lookback.drain(..self.lookback.len() - LOOKBACK);
        }
    }
}

fn match_zmodem(data: &[u8]) -> Match {
    let prefix = ZMODEM_HEX_PREFIX;
    let shared = data.len().min(prefix.len());
    if data[..shared] != prefix[..shared] {
        return Match::No;
    }
    if data.len() < prefix.len() {
        // `**` alone is common; `**` ZDLE is not.
        return Match::Partial {
            strong: data.len() >= 3,
        };
    }
    match parse_hex_digits(&data[prefix.len()..]) {
        Parsed::Incomplete => Match::Partial { strong: true },
        Parsed::Done(header, used) => {
            let direction = match header.kind {
                kind::ZRQINIT => Direction::Download,
                kind::ZRINIT => Direction::Upload,
                _ => return Match::No,
            };
            Match::Full {
                len: prefix.len() + used,
                direction,
                trzsz: None,
            }
        }
        Parsed::Bad(_) | Parsed::Cancelled => Match::No,
    }
}

/// Walks a trzsz magic line; `None` from a step means the data ended (partial).
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.at).copied()
    }

    /// Reads 1..=`max` ASCII digits. `Err` is a mismatch, `Ok(None)` the data's end.
    fn digits(&mut self, max: usize) -> Result<Option<String>, ()> {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if !byte.is_ascii_digit() {
                break;
            }
            self.at += 1;
            if self.at - start > max {
                return Err(());
            }
        }
        if self.at == self.data.len() {
            return Ok(None);
        }
        if self.at == start {
            return Err(());
        }
        Ok(Some(
            String::from_utf8_lossy(&self.data[start..self.at]).into_owned(),
        ))
    }

    fn expect(&mut self, byte: u8) -> Result<Option<()>, ()> {
        match self.peek() {
            None => Ok(None),
            Some(found) if found == byte => {
                self.at += 1;
                Ok(Some(()))
            }
            Some(_) => Err(()),
        }
    }
}

fn match_trzsz(data: &[u8]) -> Match {
    let prefix = TRZSZ_MAGIC_PREFIX;
    let shared = data.len().min(prefix.len());
    if data[..shared] != prefix[..shared] {
        return Match::No;
    }
    if data.len() < prefix.len() {
        // `::` is common in code; `::TRZSZ:` is not.
        return Match::Partial {
            strong: data.len() >= 8,
        };
    }
    let mut cursor = Cursor {
        data,
        at: prefix.len(),
    };
    match parse_trzsz_rest(&mut cursor) {
        Err(()) => Match::No,
        Ok(None) => {
            if cursor.at >= MAX_TRZSZ_LINE {
                Match::No
            } else {
                Match::Partial { strong: true }
            }
        }
        Ok(Some((mode, version, unique_id))) => {
            let direction = if mode == 'S' {
                Direction::Download
            } else {
                Direction::Upload
            };
            let remote_windows = unique_id
                .as_deref()
                .is_some_and(|id| id == "1" || (id.len() == 13 && id.ends_with("10")));
            Match::Full {
                len: cursor.at,
                direction,
                trzsz: Some(TrzszHandshake {
                    mode,
                    version,
                    unique_id,
                    remote_windows,
                }),
            }
        }
    }
}

type TrzszLine = (char, String, Option<String>);

fn parse_trzsz_rest(cursor: &mut Cursor<'_>) -> Result<Option<TrzszLine>, ()> {
    let Some(mode) = cursor.peek() else {
        return Ok(None);
    };
    if !matches!(mode, b'R' | b'S' | b'D') {
        return Err(());
    }
    cursor.at += 1;
    if cursor.expect(b':')?.is_none() {
        return Ok(None);
    }
    let mut version = String::new();
    for part in 0..3 {
        if part > 0 {
            if cursor.expect(b'.')?.is_none() {
                return Ok(None);
            }
            version.push('.');
        }
        let Some(digits) = cursor.digits(6)? else {
            return Ok(None);
        };
        version.push_str(&digits);
    }
    let mut unique_id = None;
    if cursor.peek() == Some(b':') {
        cursor.at += 1;
        let Some(id) = cursor.digits(20)? else {
            return Ok(None);
        };
        unique_id = Some(id);
        // Later versions may add fields; accept printable text up to the line end.
        while let Some(byte) = cursor.peek() {
            if !(0x20..0x7f).contains(&byte) {
                break;
            }
            cursor.at += 1;
            if cursor.at >= MAX_TRZSZ_LINE {
                return Err(());
            }
        }
    }
    match cursor.peek() {
        None => Ok(None),
        Some(b'\r' | b'\n') => {
            cursor.at += 1;
            if cursor.peek() == Some(b'\n') && cursor.data[cursor.at - 1] == b'\r' {
                cursor.at += 1;
            }
            Ok(Some((char::from(mode), version, unique_id)))
        }
        Some(_) => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::frame::{Header, caps, hex_header};

    fn zrqinit() -> Vec<u8> {
        hex_header(Header::new(kind::ZRQINIT))
    }

    fn zrinit() -> Vec<u8> {
        hex_header(Header::with_flags(
            kind::ZRINIT,
            caps::CANFDX | caps::CANOVIO | caps::CANFC32,
        ))
    }

    #[test]
    fn a_zmodem_header_starts_a_transfer_after_the_text_before_it() {
        let mut chunk = b"rz\r".to_vec();
        chunk.extend(zrqinit());
        let scan = Detector::new().feed(&chunk);
        assert_eq!(scan.output, b"rz\r");
        let handshake = scan.handshake.expect("ZRQINIT starts a download");
        assert_eq!(handshake.protocol, Protocol::Zmodem);
        assert_eq!(handshake.direction, Direction::Download);
        assert_eq!(handshake.bytes, zrqinit());

        let mut chunk = b"rz waiting to receive.".to_vec();
        chunk.extend(zrinit());
        let handshake = Detector::new().feed(&chunk).handshake.unwrap();
        assert_eq!(handshake.direction, Direction::Upload);
    }

    #[test]
    fn a_header_split_across_chunks_is_found() {
        let header = zrinit();
        for split in 1..header.len() {
            let mut detector = Detector::new();
            let first = detector.feed(&header[..split]);
            let (shown, bytes) = match first.handshake {
                // The 18 bytes up to the CRC already make the header complete.
                Some(handshake) => {
                    let mut bytes = handshake.bytes;
                    bytes.extend_from_slice(&header[split..]);
                    (first.output.len(), bytes)
                }
                None => {
                    let second = detector.feed(&header[split..]);
                    let handshake = second
                        .handshake
                        .unwrap_or_else(|| panic!("split at {split}"));
                    (first.output.len() + second.output.len(), handshake.bytes)
                }
            };
            assert_eq!(bytes, header, "split at {split}");
            // Only a weak start ("*" or "**") was shown before the header was known.
            assert!(shown <= 2, "split at {split}");
        }
    }

    #[test]
    fn a_header_with_a_bad_check_or_another_type_does_not_start_a_transfer() {
        let mut damaged = zrqinit();
        damaged[8] = b'1';
        let scan = Detector::new().feed(&damaged);
        assert!(scan.handshake.is_none());
        assert_eq!(scan.output, damaged);
        let zfin = hex_header(Header::new(kind::ZFIN));
        assert!(Detector::new().feed(&zfin).handshake.is_none());
    }

    #[test]
    fn trzsz_magic_lines_start_transfers() {
        let cases = [
            (
                &b"\x1b7\x07::TRZSZ:TRANSFER:R:1.1.6:0013253960\r\n"[..],
                'R',
                Direction::Upload,
            ),
            (
                b"::TRZSZ:TRANSFER:D:1.1.6:0013253961\r\n",
                'D',
                Direction::Upload,
            ),
            (
                b"::TRZSZ:TRANSFER:S:1.1.6:0013253962\n",
                'S',
                Direction::Download,
            ),
        ];
        for (line, mode, direction) in cases {
            let scan = Detector::new().feed(line);
            let handshake = scan.handshake.expect("magic line");
            assert_eq!(handshake.protocol, Protocol::Trzsz);
            assert_eq!(handshake.direction, direction);
            let trzsz = handshake.trzsz.unwrap();
            assert_eq!(trzsz.mode, mode);
            assert_eq!(trzsz.version, "1.1.6");
            assert!(!trzsz.remote_windows);
            assert!(handshake.bytes.starts_with(b"::TRZSZ"));
        }
        let windows = Detector::new()
            .feed(b"::TRZSZ:TRANSFER:R:1.1.6:5555555555510\r\n")
            .handshake
            .unwrap();
        assert!(windows.trzsz.unwrap().remote_windows);
    }

    #[test]
    fn an_incomplete_trzsz_line_waits_and_a_repeated_id_is_ignored() {
        let line = b"::TRZSZ:TRANSFER:S:1.1.6:0013253960\r\n";
        let mut detector = Detector::new();
        let first = detector.feed(&line[..20]);
        assert!(first.output.is_empty() && first.handshake.is_none());
        assert_eq!(detector.pending(), 20);
        assert!(detector.feed(&line[20..]).handshake.is_some());
        // The same line redrawn (tmux, a screen refresh) does not start a second transfer.
        let again = detector.feed(line);
        assert!(again.handshake.is_none());
        assert_eq!(again.output, line);
    }

    #[test]
    fn text_that_only_resembles_a_handshake_is_passed_on() {
        let mut detector = Detector::new();
        let text = b"**bold** a::b std::vec ::TRZSZ:TRANSFER:X:1 ::TRZSZ:TRANSFER:R:1.1\n\
            ::TRZSZ:TRANSFER:R:1.1.6 trailing\r\nrz sz *\x18 B0000 Password:";
        let mut output = Vec::new();
        for chunk in text.chunks(7) {
            let scan = detector.feed(chunk);
            assert!(scan.handshake.is_none());
            output.extend(scan.output);
        }
        output.extend(detector.flush());
        assert_eq!(output, text);
        // A prompt ending in ":" or "*" is shown at once.
        let mut detector = Detector::new();
        assert_eq!(detector.feed(b"Password:").output, b"Password:");
        assert_eq!(detector.feed(b"rating: **").output, b"rating: **");
    }

    #[test]
    fn random_binary_never_starts_a_transfer() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut detector = Detector::new();
        let (mut total, mut expected) = (0, 0);
        for round in 0..256 {
            let len = 1 + round * 37 % 8192;
            expected += len;
            let chunk: Vec<u8> = (0..len)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    // Bias toward the bytes a handshake uses.
                    match state % 8 {
                        0 => b'*',
                        1 => crate::ZDLE,
                        2 => b':',
                        3 => b"0123456789abcdefB"[(state >> 8) as usize % 17],
                        _ => (state >> 16) as u8,
                    }
                })
                .collect();
            let scan = detector.feed(&chunk);
            assert!(scan.handshake.is_none());
            total += scan.output.len();
        }
        total += detector.flush().len();
        assert_eq!(total, expected);
    }
}
