//! Receiving with ZMODEM: the remote end runs `sz`.

use std::time::{Duration, Instant};

use super::drain::{Drain, is_shell_text, is_text_byte};
use super::frame::{
    Format, Header, HeaderScan, Parsed, ZCRCG, ZCRCQ, ZCRCW, caps, hex_header, kind,
    parse_subpacket, scan_header,
};
use crate::{
    InbandError, InbandEvent, IncomingDecision, IncomingFile, Outcome, Owed, Quiet, Watchdog,
    clean_path,
};

/// How long to wait for the sender's closing `OO` before finishing anyway.
const OVER_AND_OUT_WAIT: Duration = Duration::from_secs(1);
/// How long text that arrived while the user decides may go without a header after it
/// before the remote program counts as gone.
const STRAY_TEXT_WAIT: Duration = Duration::from_secs(2);
/// The most stray text held while waiting for a header.
const MAX_STRAY_TEXT: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Headers,
    Zsinit {
        crc32: bool,
    },
    Zfile {
        crc32: bool,
    },
    Data {
        crc32: bool,
    },
    OverAndOut {
        seen: u8,
    },
    /// Stopped early: swallowing what the remote end still sends (see [`Drain`]).
    Draining,
    Done,
}

/// How a header ends the session.
enum End {
    /// At once; the rest of the buffer is the leftover.
    Finish(Outcome),
    /// Cancel the remote end and drain what it still sends.
    Stop(Outcome),
}

/// Bytes outside headers that arrived while the user decides. The remote program only
/// repeats its headers then, but text alone does not tell that it gave up: `sz -v`
/// names the file it is about to send, and a damaged header reads like text too. Once
/// shell text is among them, only when no header follows within [`STRAY_TEXT_WAIT`] is
/// the remote program taken to be gone. A header clears them.
#[derive(Debug, Default)]
struct Stray {
    /// Since the last header (line breaks before a prompt included).
    text: Vec<u8>,
    /// Shell text is among them: the wait runs.
    armed: bool,
    /// The first tick after shell text arrived.
    since: Option<Instant>,
}

impl Stray {
    fn hold(&mut self, mut bytes: &[u8]) {
        if !self.armed {
            // Before shell text, only line breaks and the like can belong to it, not
            // what a split header leaves behind (an XON, a high-bit line end).
            let first_text = bytes.iter().position(|&b| is_shell_text(&[b]));
            let before = &bytes[..first_text.unwrap_or(bytes.len())];
            if let Some(last) = before.iter().rposition(|&b| !is_text_byte(b)) {
                self.text.clear();
                bytes = &bytes[last + 1..];
            }
            self.armed = first_text.is_some();
        }
        self.text.extend_from_slice(bytes);
        if self.text.len() > MAX_STRAY_TEXT {
            let excess = self.text.len() - MAX_STRAY_TEXT;
            self.text.drain(..excess);
        }
    }
}

#[derive(Debug)]
struct Current {
    index: usize,
    received: u64,
    size: Option<u64>,
    path: Vec<String>,
}

#[derive(Debug)]
pub(super) struct Receiver {
    buf: Vec<u8>,
    reading: Reading,
    location_ready: bool,
    offered: Option<IncomingFile>,
    offer_shown: bool,
    current: Option<Current>,
    next_index: usize,
    completed: usize,
    watchdog: Watchdog,
    over_and_out_since: Option<Instant>,
    pending_progress: Option<(usize, u64, Option<u64>)>,
    drain: Option<Drain>,
    stray: Stray,
    /// The user's answer to the shown offer, given while held text waited for a header
    /// (see [`Stray`]): the remote program may be gone, so nothing is written yet. Only
    /// the sender's next `ZFILE` carries the answer: another header just ends the wait
    /// (a `ZRQINIT` is answered with `ZRINIT`). That a sender then sends `ZFILE` again,
    /// and repeats an unanswered `ZFILE` by itself, is assumed from the specification
    /// and has not been checked against a real `sz` (delivery's external checks do).
    /// Should it not, nothing is written either: with no header in time, or no `ZFILE`
    /// before the watchdog expires, the session ends with a cancel and the answer is
    /// dropped.
    decided: Option<IncomingDecision>,
    /// The cancel sequence, once this side stopped the transfer: owed to the sender
    /// even when the window cancels with it unhandled. (The `ZFIN` answering the
    /// sender's is not: the session finishes only after the sender's `OO`, which
    /// answers it, or after waiting for one.)
    closing: Option<Vec<u8>>,
}

fn our_zrinit() -> Vec<u8> {
    hex_header(Header::with_flags(
        kind::ZRINIT,
        caps::CANFDX | caps::CANOVIO | caps::CANFC32,
    ))
}

impl Receiver {
    /// Starts on the sender's `ZRQINIT`: answers `ZRINIT` at once (so `sz` keeps
    /// waiting) and asks where to save.
    pub(super) fn start(bytes: &[u8]) -> (Self, Vec<InbandEvent>) {
        let mut receiver = Self {
            buf: Vec::new(),
            reading: Reading::Headers,
            location_ready: false,
            offered: None,
            offer_shown: false,
            current: None,
            next_index: 0,
            completed: 0,
            watchdog: Watchdog::default(),
            over_and_out_since: None,
            pending_progress: None,
            drain: None,
            stray: Stray::default(),
            decided: None,
            closing: None,
        };
        let mut events = vec![InbandEvent::ChooseSaveLocation];
        // The handshake itself is a ZRQINIT, which the first pass answers with ZRINIT.
        receiver.buf.extend_from_slice(bytes);
        receiver.process(&mut events);
        (receiver, events)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.reading == Reading::Done
    }

    /// Stopped early and waiting for the remote end to let go of the terminal.
    pub(super) fn is_stopping(&self) -> bool {
        self.reading == Reading::Draining
    }

    /// Whether the session waits on the window before anything can go on.
    fn waiting_on_user(&self) -> bool {
        self.current.is_none() && (self.offer_shown || !self.location_ready)
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() {
            return events;
        }
        if let Some(drain) = &mut self.drain {
            if let Some(leftover) = drain.feed(bytes) {
                self.finish_drain(leftover, &mut events);
            }
            return events;
        }
        self.buf.extend_from_slice(bytes);
        self.process(&mut events);
        events
    }

    pub(super) fn confirm_save_location(&mut self) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() || self.is_stopping() || self.location_ready {
            return events;
        }
        self.location_ready = true;
        self.show_offer(&mut events);
        events
    }

    pub(super) fn decide_incoming(&mut self, decision: IncomingDecision) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() || self.is_stopping() || !self.offer_shown {
            return events;
        }
        if self.offered.is_none() {
            return events;
        }
        self.offer_shown = false;
        if self.stray.armed {
            // Text arrived and no header after it yet: answering a sender that may be
            // gone would put a frame on the shell's line. Hold the answer.
            self.decided = Some(decision);
            return events;
        }
        if let Some(offer) = self.offered.take() {
            Self::answer(&mut self.current, offer, decision, &mut events);
        }
        // Bytes that arrived while the user decided (a repeated ZFILE) are handled now.
        self.process(&mut events);
        events
    }

    /// Tells the sender what becomes of `offer`.
    fn answer(
        current: &mut Option<Current>,
        offer: IncomingFile,
        decision: IncomingDecision,
        events: &mut Vec<InbandEvent>,
    ) {
        match decision {
            IncomingDecision::Accept { .. } => {
                *current = Some(Current {
                    index: offer.index,
                    received: 0,
                    size: offer.size,
                    path: offer.path,
                });
                events.push(InbandEvent::Write(hex_header(Header::with_position(
                    kind::ZRPOS,
                    0,
                ))));
            }
            IncomingDecision::Skip => {
                events.push(InbandEvent::Write(hex_header(Header::new(kind::ZSKIP))));
                events.push(InbandEvent::FileSkipped { index: offer.index });
            }
        }
    }

    pub(super) fn cancel(&mut self) -> Vec<InbandEvent> {
        self.end_with_cancel(Outcome::Cancelled)
    }

    /// Cancels the remote end; the session finishes with `outcome` once the remote end
    /// let go of the terminal.
    pub(super) fn end_with_cancel(&mut self, outcome: Outcome) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() || self.is_stopping() {
            return events;
        }
        self.flush_progress(&mut events);
        self.stop(outcome, true, &mut events);
        events
    }

    /// The queued write still owed to the sender once a cancel found the session
    /// finished or stopping (see the crate docs).
    pub(super) fn owed(&self) -> Owed {
        match &self.closing {
            Some(bytes) if self.is_finished() || self.is_stopping() => Owed::Only(bytes.clone()),
            _ => Owed::Nothing,
        }
    }

    pub(super) fn tick(&mut self, now: Instant) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() {
            return events;
        }
        if let Some(drain) = &mut self.drain {
            if let Some(leftover) = drain.tick(now) {
                self.finish_drain(leftover, &mut events);
            }
            return events;
        }
        if let Reading::OverAndOut { .. } = self.reading {
            let since = *self.over_and_out_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= OVER_AND_OUT_WAIT {
                self.finish(
                    Outcome::Completed {
                        files: self.completed,
                    },
                    &mut events,
                );
            }
            return events;
        }
        if self.stray.armed {
            let since = *self.stray.since.get_or_insert(now);
            if now.saturating_duration_since(since) >= STRAY_TEXT_WAIT {
                // No header followed: the remote program is gone, or the line damaged
                // what it sent. Cancel it (should it still run) and let the drain hand
                // the shell's text to the terminal once the line is quiet.
                let events = self.end_with_cancel(Outcome::Failed(InbandError::RemoteAborted));
                if let Some(drain) = &mut self.drain {
                    drain.tick(now);
                }
                return events;
            }
        }
        match self.watchdog.check(now, self.waiting_on_user()) {
            Quiet::No => {}
            Quiet::Expired => {
                let events = self.end_with_cancel(Outcome::Failed(InbandError::Timeout));
                // The quiet the drain waits for counts from now.
                if let Some(drain) = &mut self.drain {
                    drain.tick(now);
                }
                return events;
            }
            // A frame was lost: ask again for the data after the last byte received, or
            // for the next file.
            Quiet::Retry => {
                if let Some(current) = &self.current {
                    let received = current.received;
                    self.reading = Reading::Headers;
                    Self::write_header(&mut events, Header::with_position(kind::ZRPOS, received));
                } else if self.offered.is_none() {
                    events.push(InbandEvent::Write(our_zrinit()));
                }
            }
        }
        events
    }

    /// Finishes at once; the unconsumed buffer is terminal output. Only for ends where
    /// the buffer holds no part of a frame.
    fn finish(&mut self, outcome: Outcome, events: &mut Vec<InbandEvent>) {
        let leftover = std::mem::take(&mut self.buf);
        self.finish_with(outcome, leftover, events);
    }

    fn finish_with(&mut self, outcome: Outcome, leftover: Vec<u8>, events: &mut Vec<InbandEvent>) {
        self.reading = Reading::Done;
        self.buf.clear();
        self.stray = Stray::default();
        self.decided = None;
        events.push(InbandEvent::Finished { outcome, leftover });
    }

    fn finish_drain(&mut self, leftover: Vec<u8>, events: &mut Vec<InbandEvent>) {
        let outcome = self
            .drain
            .take()
            .map_or(Outcome::Cancelled, |mut drain| drain.take_outcome());
        self.finish_with(outcome, leftover, events);
    }

    /// Ends the transfer early: optionally cancels the remote end, then swallows the
    /// frames it still sends (held stray text and the unconsumed buffer first) until it
    /// lets go of the terminal.
    fn stop(&mut self, outcome: Outcome, send_cancel: bool, events: &mut Vec<InbandEvent>) {
        // An answer held for a header is moot.
        self.decided = None;
        self.closing = send_cancel.then(|| crate::ZMODEM_CANCEL.to_vec());
        if send_cancel {
            events.push(InbandEvent::Write(crate::ZMODEM_CANCEL.to_vec()));
        }
        let data = match self.reading {
            Reading::Zsinit { crc32 } | Reading::Zfile { crc32 } | Reading::Data { crc32 } => {
                Some(crc32)
            }
            _ => None,
        };
        self.reading = Reading::Draining;
        let mut drain = Drain::new(outcome, data);
        // Held bytes count only when they hold shell text: what reads as text is shown.
        let stray = std::mem::take(&mut self.stray);
        let mut pending = if stray.armed { stray.text } else { Vec::new() };
        pending.append(&mut self.buf);
        let done = drain.feed(&pending);
        self.drain = Some(drain);
        if let Some(leftover) = done {
            self.finish_drain(leftover, events);
        }
    }

    fn show_offer(&mut self, events: &mut Vec<InbandEvent>) {
        if self.location_ready
            && !self.offer_shown
            && let Some(offer) = &self.offered
        {
            self.offer_shown = true;
            events.push(InbandEvent::IncomingFile(offer.clone()));
        }
    }

    fn write_header(events: &mut Vec<InbandEvent>, header: Header) {
        events.push(InbandEvent::Write(hex_header(header)));
    }

    fn process(&mut self, events: &mut Vec<InbandEvent>) {
        let mut at = 0;
        loop {
            let rest = &self.buf[at..];
            match self.reading {
                Reading::Done | Reading::Draining => break,
                Reading::OverAndOut { seen } => {
                    // The end of the sender's ZFIN header may arrive late.
                    if seen == 0
                        && matches!(rest.first(), Some(&(b'\r' | 0x8d | b'\n' | 0x8a | 0x11)))
                    {
                        at += 1;
                        continue;
                    }
                    if rest.first() == Some(&b'O') && seen < 2 {
                        at += 1;
                        self.reading = Reading::OverAndOut { seen: seen + 1 };
                        if seen + 1 == 2 {
                            self.buf.drain(..at);
                            at = 0;
                            self.finish(
                                Outcome::Completed {
                                    files: self.completed,
                                },
                                events,
                            );
                        }
                        continue;
                    }
                    if rest.is_empty() {
                        break;
                    }
                    if seen == 0 && rest.first() == Some(&b'*') {
                        // The sender repeated its ZFIN before seeing ours.
                        match scan_header(rest) {
                            HeaderScan::Found {
                                header, consumed, ..
                            } if header.kind == kind::ZFIN => {
                                at += consumed;
                                Self::write_header(events, Header::new(kind::ZFIN));
                                continue;
                            }
                            HeaderScan::Incomplete { noise: 0 } => break,
                            _ => {}
                        }
                    }
                    self.buf.drain(..at);
                    at = 0;
                    self.finish(
                        Outcome::Completed {
                            files: self.completed,
                        },
                        events,
                    );
                }
                Reading::Headers => match scan_header(rest) {
                    HeaderScan::Incomplete { noise } => {
                        if self.stray.armed || self.waiting_on_user() || self.decided.is_some() {
                            // Held until a header shows the remote program still
                            // runs, or `tick` finds it gone (see `Stray`).
                            self.stray.hold(&rest[..noise]);
                        }
                        at += noise;
                        break;
                    }
                    HeaderScan::Cancelled => {
                        self.buf.drain(..at);
                        at = 0;
                        self.flush_progress(events);
                        self.stop(Outcome::Failed(InbandError::RemoteAborted), false, events);
                    }
                    HeaderScan::Found {
                        header,
                        format,
                        consumed,
                    } => {
                        at += consumed;
                        self.watchdog.progress();
                        // A header: the text before it was the remote program's.
                        self.stray = Stray::default();
                        if let Some(end) = self.on_header(header, format, events) {
                            self.buf.drain(..at);
                            at = 0;
                            self.flush_progress(events);
                            match end {
                                End::Finish(outcome) => self.finish(outcome, events),
                                End::Stop(outcome) => self.stop(outcome, true, events),
                            }
                        }
                    }
                },
                Reading::Zsinit { crc32 } | Reading::Zfile { crc32 } | Reading::Data { crc32 } => {
                    match parse_subpacket(rest, crc32) {
                        Parsed::Incomplete => break,
                        Parsed::Cancelled => {
                            self.buf.drain(..at);
                            at = 0;
                            self.flush_progress(events);
                            self.stop(Outcome::Failed(InbandError::RemoteAborted), false, events);
                        }
                        Parsed::Bad(skip) => {
                            at += skip;
                            self.on_damage(events);
                        }
                        Parsed::Done(packet, used) => {
                            at += used;
                            self.watchdog.progress();
                            match self.reading {
                                Reading::Zsinit { .. } => {
                                    self.reading = Reading::Headers;
                                    Self::write_header(events, Header::new(kind::ZACK));
                                }
                                Reading::Zfile { .. } => {
                                    self.reading = Reading::Headers;
                                    self.on_file_info(&packet.data, events);
                                }
                                _ => {
                                    if let Some(current) = &mut self.current {
                                        let offset = current.received;
                                        current.received += packet.data.len() as u64;
                                        self.pending_progress =
                                            Some((current.index, current.received, current.size));
                                        if !packet.data.is_empty() {
                                            events.push(InbandEvent::FileData {
                                                index: current.index,
                                                offset,
                                                data: packet.data,
                                            });
                                        }
                                        let received = current.received;
                                        match packet.end {
                                            ZCRCG => {}
                                            ZCRCQ => Self::write_header(
                                                events,
                                                Header::with_position(kind::ZACK, received),
                                            ),
                                            ZCRCW => {
                                                Self::write_header(
                                                    events,
                                                    Header::with_position(kind::ZACK, received),
                                                );
                                                self.reading = Reading::Headers;
                                            }
                                            _ => self.reading = Reading::Headers,
                                        }
                                    } else {
                                        self.reading = Reading::Headers;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        self.flush_progress(events);
        if !self.is_finished() && !self.is_stopping() {
            self.buf.drain(..at.min(self.buf.len()));
        }
    }

    /// Reports the bytes received since the last report, once per batch of subpackets.
    fn flush_progress(&mut self, events: &mut Vec<InbandEvent>) {
        if let Some((index, transferred, total)) = self.pending_progress.take() {
            events.push(InbandEvent::Progress {
                index,
                transferred,
                total,
            });
        }
    }

    fn on_damage(&mut self, events: &mut Vec<InbandEvent>) {
        match self.reading {
            Reading::Data { .. } => {
                let received = self.current.as_ref().map_or(0, |c| c.received);
                Self::write_header(events, Header::with_position(kind::ZRPOS, received));
            }
            _ => Self::write_header(events, Header::new(kind::ZNAK)),
        }
        self.reading = Reading::Headers;
    }

    /// Handles a header; returns how the session ends when the header ends it.
    fn on_header(
        &mut self,
        header: Header,
        format: Format,
        events: &mut Vec<InbandEvent>,
    ) -> Option<End> {
        let crc32 = format.crc32();
        match header.kind {
            kind::ZRQINIT => {
                if self.current.is_none() {
                    events.push(InbandEvent::Write(our_zrinit()));
                }
            }
            kind::ZSINIT => self.reading = Reading::Zsinit { crc32 },
            kind::ZFILE => self.reading = Reading::Zfile { crc32 },
            kind::ZDATA => {
                if let Some(current) = &self.current {
                    if header.position() == current.received & 0xffff_ffff {
                        self.reading = Reading::Data { crc32 };
                    } else {
                        Self::write_header(
                            events,
                            Header::with_position(kind::ZRPOS, current.received),
                        );
                    }
                }
            }
            kind::ZEOF => {
                if let Some(current) = &self.current
                    && header.position() == current.received & 0xffff_ffff
                {
                    let index = current.index;
                    self.current = None;
                    self.completed += 1;
                    self.flush_progress(events);
                    events.push(InbandEvent::FileCompleted { index });
                    events.push(InbandEvent::Write(our_zrinit()));
                }
            }
            kind::ZFIN => {
                Self::write_header(events, Header::new(kind::ZFIN));
                self.reading = Reading::OverAndOut { seen: 0 };
            }
            kind::ZCAN | kind::ZABORT | kind::ZFERR => {
                return Some(End::Finish(Outcome::Failed(InbandError::RemoteAborted)));
            }
            kind::ZCOMMAND => {
                // Running commands for the remote end is never allowed. The command's
                // subpacket follows the header, so the drain starts inside data.
                self.reading = Reading::Data { crc32 };
                return Some(End::Stop(Outcome::Failed(InbandError::Protocol(
                    "the remote end asked to run a command".into(),
                ))));
            }
            _ => {}
        }
        None
    }

    fn on_file_info(&mut self, data: &[u8], events: &mut Vec<InbandEvent>) {
        let mut fields = data.splitn(2, |&b| b == 0);
        let name = String::from_utf8_lossy(fields.next().unwrap_or_default()).into_owned();
        let info = fields
            .next()
            .map(|rest| {
                String::from_utf8_lossy(rest.split(|&b| b == 0).next().unwrap_or_default())
                    .into_owned()
            })
            .unwrap_or_default();
        let mut info = info.split_ascii_whitespace();
        let size = info.next().and_then(|size| size.parse::<u64>().ok());
        let modified = info
            .next()
            .and_then(|mtime| u64::from_str_radix(mtime, 8).ok())
            .filter(|&mtime| mtime > 0);
        // A single file: only the last component of the sender's name counts (`sz -f`
        // sends full paths), so nothing lands outside the save location's top level.
        let path: Vec<String> = clean_path([name.as_str()]).pop().into_iter().collect();
        if let Some(decision) = self.decided.take()
            && let Some(offer) = self.offered.take()
        {
            // The sender repeated the ZFILE the user answered while the line was in
            // doubt: this is the one answer to it.
            if offer.path == path {
                Self::answer(&mut self.current, offer, decision, events);
                return;
            }
            // The sender went on to another file: the one answered was not sent.
            events.push(InbandEvent::FileSkipped { index: offer.index });
        }
        if let Some(current) = &self.current {
            // The sender repeated ZFILE for the file being received.
            if current.path == path {
                Self::write_header(events, Header::with_position(kind::ZRPOS, current.received));
            }
            return;
        }
        if self
            .offered
            .as_ref()
            .is_some_and(|offer| offer.path == path)
        {
            return;
        }
        if path.is_empty() {
            Self::write_header(events, Header::new(kind::ZSKIP));
            return;
        }
        self.offered = Some(IncomingFile {
            index: self.next_index,
            path,
            is_dir: false,
            size,
            modified,
        });
        self.next_index += 1;
        self.show_offer(events);
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::{Escaper, bin_header, subpacket};
    use super::*;
    use crate::ZMODEM_CANCEL;

    const PROMPT: &[u8] = b"\r\nuser@host:~$ ";

    fn zfile(name: &str) -> Vec<u8> {
        let mut escaper = Escaper::new(false);
        let mut out = bin_header(Header::new(kind::ZFILE), Format::Bin32, &mut escaper);
        let info = format!("{name}\x003 0 0\x00");
        subpacket(&mut out, info.as_bytes(), ZCRCW, true, &mut escaper);
        out
    }

    fn writes(events: &[InbandEvent]) -> Vec<&[u8]> {
        events
            .iter()
            .filter_map(|event| match event {
                InbandEvent::Write(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .collect()
    }

    /// A receiver that showed the offer of `a.txt`, then got shell text, then the
    /// user's `decision`.
    fn holding(decision: IncomingDecision) -> Receiver {
        let (mut receiver, _) = Receiver::start(&hex_header(Header::new(kind::ZRQINIT)));
        assert!(receiver.confirm_save_location().is_empty());
        let events = receiver.feed(&zfile("a.txt"));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, InbandEvent::IncomingFile(_)))
        );
        assert!(receiver.feed(PROMPT).is_empty());
        assert!(receiver.decide_incoming(decision).is_empty());
        assert!(receiver.decided.is_some());
        receiver
    }

    #[test]
    fn a_cancel_drops_the_held_answer() {
        let mut receiver = holding(IncomingDecision::ACCEPT);
        let events = receiver.cancel();
        assert_eq!(writes(&events), [ZMODEM_CANCEL]);
        assert!(receiver.decided.is_none());
    }

    #[test]
    fn a_local_failure_drops_the_held_answer() {
        let mut receiver = holding(IncomingDecision::Skip);
        let events =
            receiver.end_with_cancel(Outcome::Failed(InbandError::Local("disk full".into())));
        assert_eq!(writes(&events), [ZMODEM_CANCEL]);
        assert!(receiver.decided.is_none());
    }

    #[test]
    fn a_finished_session_drops_the_held_answer() {
        let mut receiver = holding(IncomingDecision::ACCEPT);
        // The sender ends the batch instead.
        let mut end = hex_header(Header::new(kind::ZFIN));
        end.extend_from_slice(b"OO");
        let events = receiver.feed(&end);
        assert_eq!(writes(&events), [hex_header(Header::new(kind::ZFIN))]);
        assert!(events.iter().any(|event| matches!(
            event,
            InbandEvent::Finished {
                outcome: Outcome::Completed { files: 0 },
                ..
            }
        )));
        assert!(receiver.decided.is_none());
    }

    #[test]
    fn the_held_answer_goes_to_the_repeated_zfile_once() {
        let mut receiver = holding(IncomingDecision::ACCEPT);
        let events = receiver.feed(&zfile("a.txt"));
        assert_eq!(
            writes(&events),
            [hex_header(Header::with_position(kind::ZRPOS, 0))]
        );
        assert!(receiver.decided.is_none());
        assert!(receiver.current.is_some());
    }

    #[test]
    fn a_held_answer_to_a_file_the_sender_moved_past_is_dropped() {
        let mut receiver = holding(IncomingDecision::ACCEPT);
        let events = receiver.feed(&zfile("b.txt"));
        assert!(writes(&events).is_empty());
        assert!(events.contains(&InbandEvent::FileSkipped { index: 0 }));
        assert!(events.iter().any(|event| matches!(
            event,
            InbandEvent::IncomingFile(file) if file.index == 1 && file.path == ["b.txt"]
        )));
        assert!(receiver.current.is_none());
    }
}
