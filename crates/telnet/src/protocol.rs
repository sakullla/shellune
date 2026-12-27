//! The Telnet protocol without any IO: escaping and option negotiation.
//!
//! [`Protocol`] turns what the remote end sent into terminal bytes plus the answers
//! the negotiation owes it, and turns what the user typed into wire bytes. It keeps
//! the per-option state of RFC 1143 ("the Q method") for both sides, so an option is
//! only ever acknowledged once and two ends that both ask for the same thing cannot
//! talk each other into a loop.
//!
//! What this side agrees to:
//!
//! * performs BINARY, SUPPRESS-GO-AHEAD, TERMINAL-TYPE and NAWS when asked;
//! * lets the remote end perform BINARY, SUPPRESS-GO-AHEAD and ECHO;
//! * refuses everything else.
//!
//! [`Protocol::start`] also offers TERMINAL-TYPE, NAWS and SUPPRESS-GO-AHEAD and asks
//! the remote end to echo and suppress go-ahead, the way an interactive client opens a
//! session. It asks for BINARY in both directions too: until it is in effect a bare
//! carriage return is padded with NUL on the way out and a NUL after a carriage return
//! is dropped on the way in, which would corrupt a file sent through the terminal
//! (ZMODEM, trzsz). A remote end that refuses answers `WONT`/`DONT`; the request is
//! then settled as off and not repeated (RFC 1143), and the session keeps the NVT
//! rules.

use crate::command::{DO, DONT, IAC, SB, SE, WILL, WONT};
use crate::option::{BINARY, ECHO, NAWS, SUPPRESS_GO_AHEAD, TERMINAL_TYPE};

/// The longest subnegotiation kept. A longer one is read to its end and ignored.
const MAX_SUBNEGOTIATION: usize = 1024;

/// `IS` and `SEND` of a TERMINAL-TYPE subnegotiation (RFC 1091).
const TTYPE_IS: u8 = 0;
const TTYPE_SEND: u8 = 1;

/// The RFC 1143 state of one option on one side. This side never asks to turn an
/// option off, so the `WANTNO` states of the RFC are not needed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Q {
    /// Disabled.
    #[default]
    No,
    /// Enabled.
    Yes,
    /// Asked to enable; the answer has not arrived.
    WantYes,
}

/// Where the reader is inside the command syntax.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Parse {
    #[default]
    Data,
    Iac,
    Will,
    Wont,
    Do,
    Dont,
    Sub,
    SubIac,
}

/// Whether this side performs `option` when the remote end asks.
fn local_allowed(option: u8) -> bool {
    matches!(option, BINARY | SUPPRESS_GO_AHEAD | TERMINAL_TYPE | NAWS)
}

/// Whether the remote end may perform `option`.
fn remote_allowed(option: u8) -> bool {
    matches!(option, BINARY | SUPPRESS_GO_AHEAD | ECHO)
}

/// One Telnet connection's protocol state.
#[derive(Clone, Debug)]
pub struct Protocol {
    /// Options this side performs.
    us: [Q; 256],
    /// Options the remote end performs.
    him: [Q; 256],
    parse: Parse,
    sub: Vec<u8>,
    sub_overflow: bool,
    /// The opening offers were made. They are made once: an option the remote end
    /// refused is not asked for again.
    started: bool,
    /// The last data byte from a non-binary remote end was CR, so a NUL after it is
    /// the padding of a bare carriage return, not data.
    after_cr: bool,
    cols: u16,
    rows: u16,
}

impl Protocol {
    /// A connection with nothing negotiated yet and a `cols`×`rows` window.
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            us: [Q::No; 256],
            him: [Q::No; 256],
            parse: Parse::Data,
            sub: Vec::new(),
            sub_overflow: false,
            started: false,
            after_cr: false,
            cols,
            rows,
        }
    }

    /// The opening offers of an interactive client, to write before anything else.
    /// Later calls return nothing.
    #[must_use]
    pub fn start(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if std::mem::replace(&mut self.started, true) {
            return out;
        }
        self.ask_local(TERMINAL_TYPE, &mut out);
        self.ask_local(NAWS, &mut out);
        self.ask_local(SUPPRESS_GO_AHEAD, &mut out);
        self.ask_remote(SUPPRESS_GO_AHEAD, &mut out);
        self.ask_remote(ECHO, &mut out);
        self.ask_local(BINARY, &mut out);
        self.ask_remote(BINARY, &mut out);
        out
    }

    /// Whether this side currently performs `option`.
    #[must_use]
    pub fn local_enabled(&self, option: u8) -> bool {
        self.us[usize::from(option)] == Q::Yes
    }

    /// Whether the remote end currently performs `option`.
    #[must_use]
    pub fn remote_enabled(&self, option: u8) -> bool {
        self.him[usize::from(option)] == Q::Yes
    }

    /// Whether the remote end echoes what is typed.
    #[must_use]
    pub fn remote_echoes(&self) -> bool {
        self.remote_enabled(ECHO)
    }

    /// The window size last given, as columns and rows.
    #[must_use]
    pub fn window_size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Reads bytes from the remote end.
    ///
    /// Terminal data is appended to `data`; the answers the negotiation owes the
    /// remote end are appended to `reply` and have to be written back in order. A
    /// command split across two reads is completed by the second.
    pub fn receive(&mut self, input: &[u8], data: &mut Vec<u8>, reply: &mut Vec<u8>) {
        for &byte in input {
            self.receive_byte(byte, data, reply);
        }
    }

    fn receive_byte(&mut self, byte: u8, data: &mut Vec<u8>, reply: &mut Vec<u8>) {
        match self.parse {
            Parse::Data => {
                if byte == IAC {
                    self.parse = Parse::Iac;
                } else {
                    self.data_byte(byte, data);
                }
            }
            Parse::Iac => self.command(byte, data),
            Parse::Will => {
                self.parse = Parse::Data;
                self.on_will(byte, reply);
            }
            Parse::Wont => {
                self.parse = Parse::Data;
                self.on_wont(byte, reply);
            }
            Parse::Do => {
                self.parse = Parse::Data;
                self.on_do(byte, reply);
            }
            Parse::Dont => {
                self.parse = Parse::Data;
                self.on_dont(byte, reply);
            }
            Parse::Sub => {
                if byte == IAC {
                    self.parse = Parse::SubIac;
                } else {
                    self.sub_byte(byte);
                }
            }
            Parse::SubIac => match byte {
                IAC => {
                    self.parse = Parse::Sub;
                    self.sub_byte(IAC);
                }
                SE => {
                    self.parse = Parse::Data;
                    self.subnegotiation(reply);
                }
                other => {
                    // A command inside a subnegotiation ends it without an SE: what
                    // was gathered is dropped and the command is read as one.
                    self.sub.clear();
                    self.sub_overflow = false;
                    self.command(other, data);
                }
            },
        }
    }

    fn data_byte(&mut self, byte: u8, data: &mut Vec<u8>) {
        if self.after_cr && byte == 0 && !self.remote_enabled(BINARY) {
            self.after_cr = false;
            return;
        }
        self.after_cr = byte == b'\r';
        data.push(byte);
    }

    /// The byte after an `IAC`.
    fn command(&mut self, byte: u8, data: &mut Vec<u8>) {
        self.parse = match byte {
            IAC => {
                self.after_cr = false;
                data.push(IAC);
                Parse::Data
            }
            WILL => Parse::Will,
            WONT => Parse::Wont,
            DO => Parse::Do,
            DONT => Parse::Dont,
            SB => {
                self.sub.clear();
                self.sub_overflow = false;
                Parse::Sub
            }
            // NOP, data mark, break, go-ahead and the editing functions carry
            // nothing a terminal emulator acts on.
            _ => Parse::Data,
        };
    }

    fn sub_byte(&mut self, byte: u8) {
        if self.sub.len() < MAX_SUBNEGOTIATION {
            self.sub.push(byte);
        } else {
            self.sub_overflow = true;
        }
    }

    fn subnegotiation(&mut self, reply: &mut Vec<u8>) {
        let sub = std::mem::take(&mut self.sub);
        let overflow = std::mem::take(&mut self.sub_overflow);
        if overflow {
            return;
        }
        if sub.as_slice() == [TERMINAL_TYPE, TTYPE_SEND] && self.local_enabled(TERMINAL_TYPE) {
            reply.extend_from_slice(&[IAC, SB, TERMINAL_TYPE, TTYPE_IS]);
            reply.extend_from_slice(crate::TERMINAL_TYPE.as_bytes());
            reply.extend_from_slice(&[IAC, SE]);
        }
    }

    fn on_will(&mut self, option: u8, reply: &mut Vec<u8>) {
        let state = &mut self.him[usize::from(option)];
        match *state {
            Q::No => {
                if remote_allowed(option) {
                    *state = Q::Yes;
                    reply.extend_from_slice(&[IAC, DO, option]);
                } else {
                    reply.extend_from_slice(&[IAC, DONT, option]);
                }
            }
            Q::Yes => {}
            Q::WantYes => *state = Q::Yes,
        }
    }

    fn on_wont(&mut self, option: u8, reply: &mut Vec<u8>) {
        let state = &mut self.him[usize::from(option)];
        match *state {
            Q::No => {}
            Q::Yes => {
                *state = Q::No;
                reply.extend_from_slice(&[IAC, DONT, option]);
            }
            Q::WantYes => *state = Q::No,
        }
    }

    fn on_do(&mut self, option: u8, reply: &mut Vec<u8>) {
        let index = usize::from(option);
        match self.us[index] {
            Q::No => {
                if local_allowed(option) {
                    self.us[index] = Q::Yes;
                    reply.extend_from_slice(&[IAC, WILL, option]);
                    self.local_enabled_now(option, reply);
                } else {
                    reply.extend_from_slice(&[IAC, WONT, option]);
                }
            }
            Q::Yes => {}
            Q::WantYes => {
                self.us[index] = Q::Yes;
                self.local_enabled_now(option, reply);
            }
        }
    }

    fn on_dont(&mut self, option: u8, reply: &mut Vec<u8>) {
        let state = &mut self.us[usize::from(option)];
        match *state {
            Q::No => {}
            Q::Yes => {
                *state = Q::No;
                reply.extend_from_slice(&[IAC, WONT, option]);
            }
            Q::WantYes => *state = Q::No,
        }
    }

    /// What this side sends the moment it starts performing `option`.
    fn local_enabled_now(&self, option: u8, reply: &mut Vec<u8>) {
        if option == NAWS {
            self.write_naws(reply);
        }
    }

    fn ask_local(&mut self, option: u8, out: &mut Vec<u8>) {
        let state = &mut self.us[usize::from(option)];
        if *state == Q::No {
            *state = Q::WantYes;
            out.extend_from_slice(&[IAC, WILL, option]);
        }
    }

    fn ask_remote(&mut self, option: u8, out: &mut Vec<u8>) {
        let state = &mut self.him[usize::from(option)];
        if *state == Q::No {
            *state = Q::WantYes;
            out.extend_from_slice(&[IAC, DO, option]);
        }
    }

    /// Records a new window size and returns the NAWS report to send, which is empty
    /// while the remote end has not agreed to window size reports.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Vec<u8> {
        self.cols = cols;
        self.rows = rows;
        let mut out = Vec::new();
        if self.local_enabled(NAWS) {
            self.write_naws(&mut out);
        }
        out
    }

    fn write_naws(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[IAC, SB, NAWS]);
        for byte in self
            .cols
            .to_be_bytes()
            .into_iter()
            .chain(self.rows.to_be_bytes())
        {
            out.push(byte);
            if byte == IAC {
                out.push(IAC);
            }
        }
        out.extend_from_slice(&[IAC, SE]);
    }

    /// Turns typed bytes into wire bytes, appended to `out`.
    ///
    /// A data byte of 255 is doubled. Until this side sends in BINARY mode, a carriage
    /// return that is not part of CR LF is sent as CR NUL, as RFC 854 asks of a bare
    /// carriage return.
    pub fn encode(&self, input: &[u8], out: &mut Vec<u8>) {
        let binary = self.local_enabled(BINARY);
        out.reserve(input.len());
        for (index, &byte) in input.iter().enumerate() {
            out.push(byte);
            if byte == IAC {
                out.push(IAC);
            } else if byte == b'\r' && !binary && input.get(index + 1) != Some(&b'\n') {
                out.push(0);
            }
        }
    }
}

/// `input` with every data byte of 255 doubled, as both directions send it.
#[must_use]
pub fn escape_iac(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for &byte in input {
        out.push(byte);
        if byte == IAC {
            out.push(IAC);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receive(protocol: &mut Protocol, input: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut data = Vec::new();
        let mut reply = Vec::new();
        protocol.receive(input, &mut data, &mut reply);
        (data, reply)
    }

    #[test]
    fn commands_split_across_reads_are_completed() {
        let mut protocol = Protocol::new(80, 24);
        let wire = [
            b'a',
            IAC,
            DO,
            TERMINAL_TYPE,
            IAC,
            SB,
            TERMINAL_TYPE,
            1,
            IAC,
            SE,
            IAC,
            IAC,
            b'b',
        ];
        let mut data = Vec::new();
        let mut reply = Vec::new();
        for byte in wire {
            protocol.receive(&[byte], &mut data, &mut reply);
        }
        assert_eq!(data, vec![b'a', IAC, b'b']);
        assert!(reply.ends_with(b"xterm-256color\xff\xf0"));
    }

    #[test]
    fn other_commands_and_oversized_subnegotiations_are_ignored() {
        let mut protocol = Protocol::new(80, 24);
        let _ = receive(&mut protocol, &[IAC, DO, TERMINAL_TYPE]);
        // NOP, go-ahead and an over-long subnegotiation with a doubled IAC inside.
        let mut wire = vec![b'a', IAC, 241, IAC, 249, IAC, SB, TERMINAL_TYPE, TTYPE_SEND];
        wire.extend(std::iter::repeat_n(b'x', MAX_SUBNEGOTIATION + 10));
        wire.extend_from_slice(&[IAC, IAC, IAC, SE, b'b']);
        let (data, reply) = receive(&mut protocol, &wire);
        assert_eq!(data, b"ab".to_vec());
        assert!(reply.is_empty());
        // A command inside a subnegotiation ends it and is read as a command.
        let (data, reply) = receive(&mut protocol, &[IAC, SB, 5, 6, IAC, WILL, 39, b'c']);
        assert_eq!(data, b"c".to_vec());
        assert_eq!(reply, vec![IAC, DONT, 39]);
    }
}
