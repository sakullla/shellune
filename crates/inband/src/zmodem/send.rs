//! Sending with ZMODEM: the remote end runs `rz`.

use std::time::Instant;

use super::drain::{Drain, is_shell_text};
use super::frame::{
    Escaper, Format, Header, HeaderScan, ZCBIN, ZCRCE, ZCRCG, ZCRCQ, ZCRCW, bin_header, caps,
    hex_header, kind, scan_header, subpacket,
};
use crate::{InbandError, InbandEvent, Outcome, OutgoingFile, Owed, Quiet, Watchdog};

/// Bytes per data subpacket.
const SUBPACKET: usize = 1024;
/// Bytes asked of the window per read while streaming.
const STREAM_BLOCK: usize = 16 * 1024;
/// Bytes sent beyond the last acknowledged position before waiting for a `ZACK`.
const WINDOW: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Waiting for the user to choose files.
    ChooseFiles,
    /// `ZFILE` sent; waiting for `ZRPOS` or `ZSKIP`.
    FileOffered,
    Sending,
    /// `ZEOF` sent; waiting for `ZRINIT`.
    EndOfFile,
    /// `ZFIN` sent; waiting for the receiver's `ZFIN`.
    Closing,
    /// Stopped early: swallowing what the receiver still sends (see [`Drain`]).
    Draining,
    Done,
}

/// ZMODEM positions are 32 bits.
const WRAP: u64 = 1 << 32;

/// The 64-bit offset a 32-bit position from the receiver names: the one at or before
/// `near` (the receiver never acknowledges or asks for bytes not yet sent).
fn unwrap_position(wrapped: u64, near: u64) -> u64 {
    let candidate = (near & !(WRAP - 1)) | (wrapped & (WRAP - 1));
    if candidate > near && candidate >= WRAP {
        candidate - WRAP
    } else {
        candidate
    }
}

#[derive(Debug, Default)]
struct Data {
    /// The next byte to send.
    position: u64,
    acknowledged: u64,
    /// The offset of the read the window was asked for.
    reading: Option<(u64, usize)>,
    /// A new `ZDATA` header must precede the next subpacket.
    needs_header: bool,
    waiting_for_ack: bool,
}

#[derive(Debug)]
pub(super) struct Sender {
    buf: Vec<u8>,
    stage: Stage,
    files: Vec<OutgoingFile>,
    current: usize,
    data: Data,
    format: Format,
    /// The receiver's buffer size; non-zero means it cannot take a stream.
    receiver_buffer: usize,
    full_duplex: bool,
    escape_control: bool,
    completed: usize,
    watchdog: Watchdog,
    drain: Option<Drain>,
    /// The write that ends the session from this side (the cancel sequence, or `OO`
    /// after the receiver's `ZFIN`), owed to the receiver even when the window cancels
    /// with it unhandled.
    closing: Option<Vec<u8>>,
}

impl Sender {
    /// Starts on the receiver's `ZRINIT` (in `bytes`) and asks for the files to send.
    pub(super) fn start(bytes: &[u8]) -> (Self, Vec<InbandEvent>) {
        let mut sender = Self {
            buf: Vec::new(),
            stage: Stage::ChooseFiles,
            files: Vec::new(),
            current: 0,
            data: Data::default(),
            format: Format::Bin16,
            receiver_buffer: 0,
            full_duplex: true,
            escape_control: false,
            completed: 0,
            watchdog: Watchdog::default(),
            drain: None,
            closing: None,
        };
        let mut events = vec![InbandEvent::ChooseUpload { directory: false }];
        sender.buf.extend_from_slice(bytes);
        sender.process(&mut events);
        (sender, events)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.stage == Stage::Done
    }

    /// Stopped early and waiting for the receiver to let go of the terminal.
    pub(super) fn is_stopping(&self) -> bool {
        self.stage == Stage::Draining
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

    pub(super) fn choose_upload(&mut self, files: Vec<OutgoingFile>) -> Vec<InbandEvent> {
        if self.stage != Stage::ChooseFiles {
            return Vec::new();
        }
        let mut events = Vec::new();
        // ZMODEM carries files only; a directory in the list is reported skipped.
        for (index, file) in files.iter().enumerate() {
            if file.is_dir {
                events.push(InbandEvent::FileSkipped { index });
            }
        }
        if files.iter().all(|file| file.is_dir) {
            events.extend(self.end_with_cancel(Outcome::Cancelled));
            return events;
        }
        self.files = files;
        self.current = 0;
        self.offer_next(&mut events);
        // Anything the receiver sent meanwhile (a repeated ZRINIT) is handled now.
        self.process(&mut events);
        events
    }

    pub(super) fn supply(&mut self, index: usize, offset: u64, data: &[u8]) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.stage != Stage::Sending
            || index != self.current
            || self.data.reading.map(|(at, _)| at) != Some(offset)
        {
            return events;
        }
        let (_, requested) = self.data.reading.take().unwrap_or_default();
        let size = self.files[self.current].size;
        let end_of_file = data.len() < requested || offset + data.len() as u64 >= size;
        let stop_and_wait = self.stop_and_wait();
        let crc32 = self.format.crc32();
        let mut escaper = Escaper::new(self.escape_control);
        let mut out = Vec::with_capacity(data.len() + data.len() / 8 + 64);
        if self.data.needs_header {
            out.extend(bin_header(
                Header::with_position(kind::ZDATA, self.data.position),
                self.format,
                &mut escaper,
            ));
            self.data.needs_header = false;
        }
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(SUBPACKET).collect()
        };
        let last = chunks.len() - 1;
        for (number, chunk) in chunks.into_iter().enumerate() {
            let end = if number < last {
                ZCRCG
            } else if end_of_file {
                ZCRCE
            } else if stop_and_wait {
                ZCRCW
            } else {
                ZCRCQ
            };
            subpacket(&mut out, chunk, end, crc32, &mut escaper);
        }
        self.data.position += data.len() as u64;
        if end_of_file {
            out.extend(bin_header(
                Header::with_position(kind::ZEOF, self.data.position),
                self.format,
                &mut escaper,
            ));
            self.stage = Stage::EndOfFile;
        }
        events.push(InbandEvent::Write(out));
        events.push(InbandEvent::Progress {
            index: self.current,
            transferred: self.data.position,
            total: Some(size),
        });
        if !end_of_file {
            if stop_and_wait {
                self.data.needs_header = true;
                self.data.waiting_for_ack = true;
            } else {
                self.continue_stream(&mut events);
            }
        }
        events
    }

    pub(super) fn cancel(&mut self) -> Vec<InbandEvent> {
        self.end_with_cancel(Outcome::Cancelled)
    }

    /// Cancels the receiver; the session finishes with `outcome` once the receiver let
    /// go of the terminal.
    pub(super) fn end_with_cancel(&mut self, outcome: Outcome) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() || self.is_stopping() {
            return events;
        }
        self.stop(outcome, true, &mut events);
        events
    }

    /// The queued write still owed to the receiver once a cancel found the session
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
        // While the user chooses files, `rz` repeats its ZRINIT every 10 s; once those
        // stop for the whole timeout, `rz` is gone and no ZFILE should follow.
        let waiting_locally = self.stage == Stage::Sending && self.data.reading.is_some();
        match self.watchdog.check(now, waiting_locally) {
            Quiet::No => {}
            Quiet::Expired => {
                let events = self.end_with_cancel(Outcome::Failed(InbandError::Timeout));
                // The quiet the drain waits for counts from now.
                if let Some(drain) = &mut self.drain {
                    drain.tick(now);
                }
                return events;
            }
            // The receiver did not answer: repeat the frame it should answer.
            Quiet::Retry => match self.stage {
                Stage::FileOffered => events.push(InbandEvent::Write(self.zfile())),
                Stage::EndOfFile => {
                    let mut escaper = Escaper::new(self.escape_control);
                    events.push(InbandEvent::Write(bin_header(
                        Header::with_position(kind::ZEOF, self.data.position),
                        self.format,
                        &mut escaper,
                    )));
                }
                Stage::Closing => {
                    events.push(InbandEvent::Write(hex_header(Header::new(kind::ZFIN))));
                }
                _ => {}
            },
        }
        events
    }

    /// Finishes at once; the unconsumed buffer is terminal output.
    fn finish(&mut self, outcome: Outcome, events: &mut Vec<InbandEvent>) {
        let leftover = std::mem::take(&mut self.buf);
        self.stage = Stage::Done;
        events.push(InbandEvent::Finished { outcome, leftover });
    }

    fn finish_drain(&mut self, leftover: Vec<u8>, events: &mut Vec<InbandEvent>) {
        let outcome = self
            .drain
            .take()
            .map_or(Outcome::Cancelled, |mut drain| drain.take_outcome());
        self.stage = Stage::Done;
        self.buf.clear();
        events.push(InbandEvent::Finished { outcome, leftover });
    }

    /// Ends the transfer early: optionally cancels the receiver, then swallows the
    /// headers it still sends (the unconsumed buffer first) until it lets go of the
    /// terminal.
    fn stop(&mut self, outcome: Outcome, send_cancel: bool, events: &mut Vec<InbandEvent>) {
        self.closing = send_cancel.then(|| crate::ZMODEM_CANCEL.to_vec());
        if send_cancel {
            events.push(InbandEvent::Write(crate::ZMODEM_CANCEL.to_vec()));
        }
        self.stage = Stage::Draining;
        let mut drain = Drain::new(outcome, None);
        let pending = std::mem::take(&mut self.buf);
        let done = drain.feed(&pending);
        self.drain = Some(drain);
        if let Some(leftover) = done {
            self.finish_drain(leftover, events);
        }
    }

    fn stop_and_wait(&self) -> bool {
        self.receiver_buffer != 0 || !self.full_duplex
    }

    fn block_len(&self) -> usize {
        if self.receiver_buffer != 0 {
            self.receiver_buffer.clamp(SUBPACKET, STREAM_BLOCK)
        } else if !self.full_duplex {
            STREAM_BLOCK / 2
        } else {
            STREAM_BLOCK
        }
    }

    fn request_read(&mut self, events: &mut Vec<InbandEvent>) {
        let len = self.block_len();
        self.data.reading = Some((self.data.position, len));
        self.data.waiting_for_ack = false;
        events.push(InbandEvent::ReadFile {
            index: self.current,
            offset: self.data.position,
            len,
        });
    }

    fn continue_stream(&mut self, events: &mut Vec<InbandEvent>) {
        if self.data.position.saturating_sub(self.data.acknowledged) < WINDOW {
            self.request_read(events);
        } else {
            self.data.waiting_for_ack = true;
        }
    }

    /// Sends `ZFILE` for the next file, or `ZFIN` when none is left.
    fn offer_next(&mut self, events: &mut Vec<InbandEvent>) {
        while self.current < self.files.len() && self.files[self.current].is_dir {
            self.current += 1;
        }
        if self.current >= self.files.len() {
            events.push(InbandEvent::Write(hex_header(Header::new(kind::ZFIN))));
            self.stage = Stage::Closing;
            return;
        }
        events.push(InbandEvent::Write(self.zfile()));
        self.stage = Stage::FileOffered;
    }

    fn zfile(&self) -> Vec<u8> {
        let file = &self.files[self.current];
        let remaining: Vec<&OutgoingFile> = self.files[self.current..]
            .iter()
            .filter(|f| !f.is_dir)
            .collect();
        let bytes_left: u64 = remaining.iter().map(|f| f.size).sum();
        let mut info = file.name().as_bytes().to_vec();
        info.push(0);
        info.extend_from_slice(
            format!(
                "{} {:o} {:o} 0 {} {}",
                file.size,
                file.modified.unwrap_or(0),
                0o100644,
                remaining.len(),
                bytes_left
            )
            .as_bytes(),
        );
        info.push(0);
        let mut escaper = Escaper::new(self.escape_control);
        let mut out = bin_header(
            Header::with_flags(kind::ZFILE, ZCBIN),
            self.format,
            &mut escaper,
        );
        subpacket(&mut out, &info, ZCRCW, self.format.crc32(), &mut escaper);
        out
    }

    fn start_data(&mut self, position: u64, events: &mut Vec<InbandEvent>) {
        self.stage = Stage::Sending;
        self.data = Data {
            position,
            acknowledged: position,
            reading: None,
            needs_header: true,
            waiting_for_ack: false,
        };
        self.request_read(events);
    }

    fn process(&mut self, events: &mut Vec<InbandEvent>) {
        let mut at = 0;
        while !self.is_finished() {
            match scan_header(&self.buf[at..]) {
                HeaderScan::Incomplete { noise } => {
                    if self.stage == Stage::ChooseFiles && is_shell_text(&self.buf[at..at + noise])
                    {
                        // While the user chooses, `rz` only repeats ZRINIT; shell text
                        // means it gave up and exited. No frame may follow.
                        self.buf.drain(..at);
                        self.finish(Outcome::Failed(InbandError::RemoteAborted), events);
                        return;
                    }
                    at += noise;
                    break;
                }
                HeaderScan::Cancelled => {
                    self.buf.drain(..at);
                    self.stop(Outcome::Failed(InbandError::RemoteAborted), false, events);
                    return;
                }
                HeaderScan::Found {
                    header, consumed, ..
                } => {
                    at += consumed;
                    self.watchdog.progress();
                    if let Some(outcome) = self.on_header(header, events) {
                        self.buf.drain(..at);
                        self.finish(outcome, events);
                        return;
                    }
                }
            }
        }
        if !self.is_finished() {
            self.buf.drain(..at);
        }
    }

    /// Handles one header from the receiver; returns the outcome when it ends the
    /// session (the rest of the buffer then becomes the leftover).
    fn on_header(&mut self, header: Header, events: &mut Vec<InbandEvent>) -> Option<Outcome> {
        match header.kind {
            kind::ZRINIT => {
                let flags = header.zf0();
                self.format = if flags & caps::CANFC32 != 0 {
                    Format::Bin32
                } else {
                    Format::Bin16
                };
                self.receiver_buffer =
                    usize::from(u16::from_le_bytes([header.data[0], header.data[1]]));
                self.full_duplex = flags & caps::CANFDX != 0;
                self.escape_control = flags & caps::ESCCTL != 0;
                match self.stage {
                    // The receiver did not get ZFILE: send it again.
                    Stage::FileOffered => events.push(InbandEvent::Write(self.zfile())),
                    Stage::EndOfFile => {
                        events.push(InbandEvent::FileCompleted {
                            index: self.current,
                        });
                        self.completed += 1;
                        self.current += 1;
                        self.offer_next(events);
                    }
                    Stage::Closing => {
                        events.push(InbandEvent::Write(hex_header(Header::new(kind::ZFIN))));
                    }
                    _ => {}
                }
            }
            kind::ZRPOS => {
                if matches!(
                    self.stage,
                    Stage::FileOffered | Stage::Sending | Stage::EndOfFile
                ) {
                    // A new file starts at the offset asked for; a resend rewinds to at
                    // most the current position.
                    let near = if self.stage == Stage::FileOffered {
                        0
                    } else {
                        self.data.position
                    };
                    self.start_data(unwrap_position(header.position(), near), events);
                }
            }
            kind::ZSKIP => {
                if matches!(self.stage, Stage::FileOffered | Stage::Sending) {
                    events.push(InbandEvent::FileSkipped {
                        index: self.current,
                    });
                    self.current += 1;
                    self.offer_next(events);
                }
            }
            kind::ZACK => {
                if self.stage == Stage::Sending {
                    let acknowledged = unwrap_position(header.position(), self.data.position);
                    if acknowledged <= self.data.position {
                        self.data.acknowledged = self.data.acknowledged.max(acknowledged);
                    }
                    if self.data.waiting_for_ack && self.data.reading.is_none() {
                        if self.stop_and_wait() {
                            self.request_read(events);
                        } else {
                            self.continue_stream(events);
                        }
                    }
                }
            }
            kind::ZNAK => match self.stage {
                Stage::FileOffered => events.push(InbandEvent::Write(self.zfile())),
                Stage::Closing => {
                    events.push(InbandEvent::Write(hex_header(Header::new(kind::ZFIN))));
                }
                _ => {}
            },
            kind::ZFIN => {
                if self.stage == Stage::Closing {
                    self.closing = Some(b"OO".to_vec());
                    events.push(InbandEvent::Write(b"OO".to_vec()));
                    return Some(Outcome::Completed {
                        files: self.completed,
                    });
                }
            }
            kind::ZCAN | kind::ZABORT | kind::ZFERR => {
                return Some(Outcome::Failed(InbandError::RemoteAborted));
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zrinit() -> Vec<u8> {
        hex_header(Header::with_flags(
            kind::ZRINIT,
            caps::CANFDX | caps::CANOVIO | caps::CANFC32,
        ))
    }

    #[test]
    fn positions_past_4_gib_are_unwrapped_against_the_current_one() {
        assert_eq!(unwrap_position(5, 0), 5);
        assert_eq!(unwrap_position(100, 50), 100);
        assert_eq!(unwrap_position(10, WRAP + 20), WRAP + 10);
        assert_eq!(unwrap_position(WRAP - 10, WRAP + 20), WRAP - 10);
        assert_eq!(unwrap_position(7, 3 * WRAP + 7), 3 * WRAP + 7);
    }

    #[test]
    fn an_upload_past_4_gib_keeps_streaming_and_resends_from_the_right_offset() {
        let (mut sender, events) = Sender::start(&zrinit());
        assert_eq!(events, [InbandEvent::ChooseUpload { directory: false }]);
        let events = sender.choose_upload(vec![OutgoingFile::file("big.bin", 5 << 30)]);
        assert!(matches!(&events[..], [InbandEvent::Write(_)]));
        let events = sender.feed(&hex_header(Header::with_position(kind::ZRPOS, 0)));
        assert_eq!(
            events,
            [InbandEvent::ReadFile {
                index: 0,
                offset: 0,
                len: STREAM_BLOCK
            }]
        );
        // Far into the file, past the 32-bit wrap, the window is full.
        sender.data.position = WRAP + 100_000;
        sender.data.acknowledged = WRAP + 100_000 - WINDOW;
        sender.data.reading = None;
        sender.data.waiting_for_ack = true;
        let events = sender.feed(&hex_header(Header::with_position(
            kind::ZACK,
            WRAP + 100_000,
        )));
        assert_eq!(sender.data.acknowledged, WRAP + 100_000);
        assert_eq!(
            events,
            [InbandEvent::ReadFile {
                index: 0,
                offset: WRAP + 100_000,
                len: STREAM_BLOCK
            }]
        );
        // A resend asks for a wrapped offset; the file is read from the real one.
        let events = sender.feed(&hex_header(Header::with_position(kind::ZRPOS, WRAP + 50)));
        assert_eq!(
            events,
            [InbandEvent::ReadFile {
                index: 0,
                offset: WRAP + 50,
                len: STREAM_BLOCK
            }]
        );
    }

    #[test]
    fn shell_text_while_choosing_files_ends_the_session_without_a_frame() {
        let (mut sender, _) = Sender::start(&zrinit());
        let mut bytes = zrinit();
        bytes.extend_from_slice(b"\r\nuser@host:~$ ");
        let events = sender.feed(&bytes);
        assert_eq!(
            events,
            [InbandEvent::Finished {
                outcome: Outcome::Failed(InbandError::RemoteAborted),
                leftover: b"user@host:~$ ".to_vec(),
            }]
        );
        assert!(
            sender
                .choose_upload(vec![OutgoingFile::file("a", 1)])
                .is_empty()
        );
    }
}
