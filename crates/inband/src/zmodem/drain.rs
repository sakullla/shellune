//! The end of a ZMODEM transfer that stopped early.
//!
//! When this end cancels (the user stopped, a local file failed, the remote end went
//! quiet) or the remote end aborts, the remote program may still have frames in flight:
//! a `sz` streams data subpackets until our cancel reaches it. Those bytes are not
//! terminal output. A [`Drain`] swallows them, following the frame structure, until the
//! remote end's own cancel sequence (lrzsz answers an abort with CANs and backspaces
//! before it exits) or a quiet line says the shell has the terminal again. Only the
//! bytes after that become the session's leftover.

use std::time::{Duration, Instant};

use super::frame::{HeaderScan, Parsed, ZCRCE, ZCRCW, kind, parse_subpacket, scan_header};
use crate::{Outcome, ZDLE};

/// How long the remote end must stay silent before a stopped transfer ends.
pub(crate) const DRAIN_QUIET: Duration = Duration::from_secs(1);
/// The longest a stopped transfer swallows output, however much keeps arriving.
pub(crate) const DRAIN_LIMIT: Duration = Duration::from_secs(10);

const BACKSPACE: u8 = 0x08;
/// CANs in a row that abort a transfer.
const CANCEL_RUN: usize = 5;
/// The most bytes kept as possible text between frames.
const MAX_TEXT: usize = 4096;

#[derive(Debug)]
pub(super) struct Drain {
    outcome: Option<Outcome>,
    buf: Vec<u8>,
    /// Inside a frame's data subpackets (`Some(crc32)`), or between frames.
    data: Option<bool>,
    /// The remote end's cancel sequence arrived: the next other byte is the shell's.
    cancel_seen: bool,
    /// Bytes between frames since the last frame; text once the remote program exited.
    text: Vec<u8>,
    heard: bool,
    quiet_since: Option<Instant>,
    started: Option<Instant>,
}

impl Drain {
    /// Starts draining with the outcome the session will report. `data` is
    /// `Some(crc32)` when the bytes that follow are data subpackets.
    pub(super) fn new(outcome: Outcome, data: Option<bool>) -> Self {
        Self {
            outcome: Some(outcome),
            buf: Vec::new(),
            data,
            cancel_seen: false,
            text: Vec::new(),
            heard: false,
            quiet_since: None,
            started: None,
        }
    }

    /// The outcome to report; call once, after [`Self::feed`] or [`Self::tick`]
    /// returned the leftover.
    pub(super) fn take_outcome(&mut self) -> Outcome {
        self.outcome.take().unwrap_or(Outcome::Cancelled)
    }

    /// Bytes from the remote end. Returns the leftover once the drain is over.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        self.heard = true;
        self.buf.extend_from_slice(bytes);
        self.process()
    }

    /// Ends the drain once the remote end stayed quiet for [`DRAIN_QUIET`], or after
    /// [`DRAIN_LIMIT`] in any case. Returns the leftover then.
    pub(super) fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        let started = *self.started.get_or_insert(now);
        match self.quiet_since {
            Some(since) if !self.heard => {
                if now.saturating_duration_since(since) >= DRAIN_QUIET {
                    return Some(self.quiet_leftover());
                }
            }
            _ => {
                self.quiet_since = Some(now);
                self.heard = false;
            }
        }
        if now.saturating_duration_since(started) >= DRAIN_LIMIT {
            // The remote end ignores the cancel: stop swallowing and show nothing of
            // what was held, since it is most likely protocol data.
            self.buf.clear();
            return Some(Vec::new());
        }
        None
    }

    /// What the terminal gets when the line went quiet: text seen between frames, if
    /// it reads as text; never the inside of a data subpacket.
    fn quiet_leftover(&mut self) -> Vec<u8> {
        if self.cancel_seen || self.data.is_some() {
            self.buf.clear();
            return Vec::new();
        }
        let mut candidate = std::mem::take(&mut self.text);
        candidate.append(&mut self.buf);
        if looks_like_text(&candidate) {
            candidate
        } else {
            Vec::new()
        }
    }

    fn process(&mut self) -> Option<Vec<u8>> {
        if !self.cancel_seen
            && let Some(end) = cancel_run_end(&self.buf)
        {
            // Everything before the remote end's cancel was protocol.
            self.buf.drain(..end);
            self.text.clear();
            self.cancel_seen = true;
        }
        if self.cancel_seen {
            let skip = self
                .buf
                .iter()
                .take_while(|&&b| b == ZDLE || b == BACKSPACE)
                .count();
            if skip < self.buf.len() {
                return Some(self.buf.split_off(skip));
            }
            self.buf.clear();
            return None;
        }
        let mut at = 0;
        loop {
            let rest = &self.buf[at..];
            match self.data {
                Some(crc32) => match parse_subpacket(rest, crc32) {
                    Parsed::Incomplete | Parsed::Cancelled => break,
                    // Damaged: find the next subpacket end.
                    Parsed::Bad(skip) => at += skip.max(1),
                    Parsed::Done(packet, used) => {
                        at += used;
                        if matches!(packet.end, ZCRCE | ZCRCW) {
                            self.data = None;
                        }
                    }
                },
                None => match scan_header(rest) {
                    HeaderScan::Incomplete { noise } => {
                        self.text.extend_from_slice(&rest[..noise]);
                        if self.text.len() > MAX_TEXT {
                            let excess = self.text.len() - MAX_TEXT;
                            self.text.drain(..excess);
                        }
                        at += noise;
                        break;
                    }
                    HeaderScan::Cancelled => break,
                    HeaderScan::Found {
                        header,
                        format,
                        consumed,
                    } => {
                        at += consumed;
                        self.text.clear();
                        if matches!(
                            header.kind,
                            kind::ZDATA | kind::ZFILE | kind::ZSINIT | kind::ZCOMMAND
                        ) {
                            self.data = Some(format.crc32());
                        }
                    }
                },
            }
        }
        self.buf.drain(..at.min(self.buf.len()));
        None
    }
}

/// Where the first run of [`CANCEL_RUN`] or more CANs ends. Inside ZMODEM a CAN is
/// always escaped, so such a run is only ever an abort.
pub(super) fn cancel_run_end(bytes: &[u8]) -> Option<usize> {
    let start = bytes
        .windows(CANCEL_RUN)
        .position(|window| window.iter().all(|&b| b == ZDLE))?;
    let run = bytes[start..].iter().take_while(|&&b| b == ZDLE).count();
    Some(start + run)
}

/// Whether bytes read as terminal text: no control bytes but line breaks, tabs, escape
/// sequences, bell and backspace.
fn looks_like_text(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| is_text_byte(b))
}

/// Whether a byte can be part of terminal text (see [`looks_like_text`]).
pub(super) fn is_text_byte(b: u8) -> bool {
    !(b < 0x20 || b == 0x7f) || matches!(b, b'\r' | b'\n' | b'\t' | 0x1b | 0x07 | BACKSPACE)
}

/// Whether bytes that arrived between frames, while the remote program should only
/// repeat its headers, can only be the shell's: printable characters that no header
/// (`*`, ZDLE, hex digits) contains. A damaged header never passes.
pub(super) fn is_shell_text(noise: &[u8]) -> bool {
    noise
        .iter()
        .any(|&b| (b.is_ascii_graphic() || b == b' ') && !b.is_ascii_hexdigit() && b != b'*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::frame::{Escaper, Format, Header, ZCRCG, bin_header, hex_header, subpacket};

    fn data_stream(len: usize) -> Vec<u8> {
        let mut escaper = Escaper::default();
        let mut out = bin_header(
            Header::with_position(kind::ZDATA, 0),
            Format::Bin32,
            &mut escaper,
        );
        let data: Vec<u8> = (0..1024u32).map(|i| (i * 7) as u8).collect();
        for _ in 0..len {
            subpacket(&mut out, &data, ZCRCG, true, &mut escaper);
        }
        out
    }

    #[test]
    fn in_flight_data_is_swallowed_until_the_remote_cancel() {
        let mut drain = Drain::new(Outcome::Cancelled, None);
        let mut stream = data_stream(8);
        stream.extend_from_slice(&[ZDLE; 10]);
        stream.extend_from_slice(&[BACKSPACE; 10]);
        stream.extend_from_slice(b"\r\nuser@host:~$ ");
        let mut leftover = None;
        for piece in stream.chunks(333) {
            assert!(leftover.is_none(), "nothing after the leftover");
            leftover = drain.feed(piece);
        }
        // The last piece holds part of the prompt; the rest would go to the terminal.
        let leftover = leftover.expect("the prompt ends the drain");
        assert!(b"\r\nuser@host:~$ ".ends_with(&leftover));
        assert!(!leftover.is_empty());
        assert_eq!(drain.take_outcome(), Outcome::Cancelled);
    }

    #[test]
    fn backspaces_split_from_the_cancel_are_still_swallowed() {
        let mut drain = Drain::new(Outcome::Cancelled, Some(true));
        assert_eq!(drain.feed(b"abc\x18\x18\x18\x18\x18\x18\x08\x08"), None);
        assert_eq!(drain.feed(b"\x08\x08"), None);
        assert_eq!(drain.feed(b"$ "), Some(b"$ ".to_vec()));
    }

    #[test]
    fn a_quiet_line_ends_the_drain_and_shows_only_text() {
        let start = Instant::now();
        // Between frames: a prompt after the last header is shown.
        let mut drain = Drain::new(Outcome::Cancelled, None);
        let mut bytes = hex_header(Header::with_position(kind::ZACK, 10));
        bytes.extend_from_slice(b"rz: done\r\n$ ");
        assert_eq!(drain.feed(&bytes), None);
        assert_eq!(drain.tick(start), None);
        assert_eq!(drain.tick(start + Duration::from_millis(500)), None);
        assert_eq!(
            drain.tick(start + DRAIN_QUIET),
            Some(b"rz: done\r\n$ ".to_vec())
        );
        // Inside data subpackets nothing is shown.
        let mut drain = Drain::new(Outcome::Cancelled, Some(true));
        let stream = data_stream(2);
        assert_eq!(drain.feed(&stream[..stream.len() - 100]), None);
        assert_eq!(drain.tick(start), None);
        assert_eq!(drain.tick(start + DRAIN_QUIET), Some(Vec::new()));
        // Binary between frames is not text.
        let mut drain = Drain::new(Outcome::Cancelled, None);
        assert_eq!(drain.feed(b"\x01\x02abc\x00"), None);
        assert_eq!(drain.tick(start), None);
        assert_eq!(drain.tick(start + DRAIN_QUIET), Some(Vec::new()));
    }

    #[test]
    fn a_remote_end_that_keeps_sending_is_given_up_on() {
        let start = Instant::now();
        let mut drain = Drain::new(Outcome::Cancelled, None);
        let stream = data_stream(1);
        let mut now = start;
        while now < start + DRAIN_LIMIT {
            assert_eq!(drain.feed(&stream), None);
            assert_eq!(drain.tick(now), None);
            now += Duration::from_millis(500);
        }
        assert_eq!(drain.tick(now), Some(Vec::new()));
    }

    #[test]
    fn shell_text_is_told_from_repeated_headers() {
        assert!(is_shell_text(b"\r\nuser@host:~$ "));
        assert!(is_shell_text(b"$ "));
        assert!(!is_shell_text(b"\r\n\x11"));
        assert!(!is_shell_text(b"**\x18B01000000"));
        assert_eq!(cancel_run_end(b"ab\x18\x18\x18\x18\x18\x18\x08"), Some(8));
        assert_eq!(cancel_run_end(b"ab\x18\x18\x18\x18"), None);
    }
}
