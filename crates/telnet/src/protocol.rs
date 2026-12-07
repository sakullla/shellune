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

    fn encode(protocol: &Protocol, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        protocol.encode(input, &mut out);
        out
    }

    #[test]
    fn the_opening_offers_terminal_type_window_size_and_asks_for_echo_and_binary() {
        let mut protocol = Protocol::new(80, 24);
        assert_eq!(
            protocol.start(),
            vec![
                IAC,
                WILL,
                TERMINAL_TYPE,
                IAC,
                WILL,
                NAWS,
                IAC,
                WILL,
                SUPPRESS_GO_AHEAD,
                IAC,
                DO,
                SUPPRESS_GO_AHEAD,
                IAC,
                DO,
                ECHO,
                IAC,
                WILL,
                BINARY,
                IAC,
                DO,
                BINARY
            ]
        );
        // Asking twice does not repeat an offer that is still waiting for its answer.
        assert!(protocol.start().is_empty());
    }

    #[test]
    fn an_answer_to_an_offer_is_not_acknowledged_again() {
        let mut protocol = Protocol::new(80, 24);
        let _ = protocol.start();
        let (data, reply) = receive(
            &mut protocol,
            &[
                IAC,
                DO,
                TERMINAL_TYPE,
                IAC,
                WILL,
                ECHO,
                IAC,
                WILL,
                SUPPRESS_GO_AHEAD,
            ],
        );
        assert!(data.is_empty());
        assert!(reply.is_empty(), "answers are not answered: {reply:?}");
        assert!(protocol.local_enabled(TERMINAL_TYPE));
        assert!(protocol.remote_echoes());
        // The same request repeated is ignored, so two ends cannot loop.
        let (_, reply) = receive(&mut protocol, &[IAC, WILL, ECHO, IAC, DO, TERMINAL_TYPE]);
        assert!(reply.is_empty());
    }

    #[test]
    fn the_terminal_type_is_reported_as_xterm_256color() {
        let mut protocol = Protocol::new(80, 24);
        let (_, reply) = receive(
            &mut protocol,
            &[IAC, DO, TERMINAL_TYPE, IAC, SB, TERMINAL_TYPE, 1, IAC, SE],
        );
        let mut expected = vec![IAC, WILL, TERMINAL_TYPE, IAC, SB, TERMINAL_TYPE, 0];
        expected.extend_from_slice(b"xterm-256color");
        expected.extend_from_slice(&[IAC, SE]);
        assert_eq!(reply, expected);
    }

    #[test]
    fn the_terminal_type_is_not_reported_before_it_was_agreed() {
        let mut protocol = Protocol::new(80, 24);
        let (_, reply) = receive(&mut protocol, &[IAC, SB, TERMINAL_TYPE, 1, IAC, SE]);
        assert!(reply.is_empty());
    }

    #[test]
    fn window_size_is_reported_when_agreed_and_again_after_a_resize() {
        let mut protocol = Protocol::new(80, 24);
        assert!(protocol.resize(100, 30).is_empty(), "not agreed yet");
        let (_, reply) = receive(&mut protocol, &[IAC, DO, NAWS]);
        assert_eq!(
            reply,
            vec![IAC, WILL, NAWS, IAC, SB, NAWS, 0, 100, 0, 30, IAC, SE]
        );
        assert_eq!(
            protocol.resize(300, 255),
            vec![IAC, SB, NAWS, 1, 44, 0, IAC, IAC, IAC, SE]
        );
        assert_eq!(protocol.window_size(), (300, 255));
    }

    #[test]
    fn a_requested_window_size_is_sent_as_soon_as_the_offer_is_accepted() {
        let mut protocol = Protocol::new(132, 43);
        let _ = protocol.start();
        let (_, reply) = receive(&mut protocol, &[IAC, DO, NAWS]);
        assert_eq!(reply, vec![IAC, SB, NAWS, 0, 132, 0, 43, IAC, SE]);
    }

    #[test]
    fn unknown_options_are_refused_and_binary_is_accepted_both_ways() {
        let mut protocol = Protocol::new(80, 24);
        let (_, reply) = receive(
            &mut protocol,
            &[
                IAC, DO, ECHO, IAC, WILL, 39, IAC, DO, BINARY, IAC, WILL, BINARY,
            ],
        );
        assert_eq!(
            reply,
            vec![
                IAC, WONT, ECHO, IAC, DONT, 39, IAC, WILL, BINARY, IAC, DO, BINARY
            ]
        );
        assert!(protocol.local_enabled(BINARY));
        assert!(protocol.remote_enabled(BINARY));
        // Turning an option off is acknowledged once.
        let (_, reply) = receive(&mut protocol, &[IAC, DONT, BINARY, IAC, WONT, BINARY]);
        assert_eq!(reply, vec![IAC, WONT, BINARY, IAC, DONT, BINARY]);
        let (_, reply) = receive(&mut protocol, &[IAC, DONT, BINARY, IAC, WONT, BINARY]);
        assert!(reply.is_empty());
    }

    #[test]
    fn requested_binary_takes_effect_when_the_remote_end_agrees() {
        let mut protocol = Protocol::new(80, 24);
        let _ = protocol.start();
        // Asked for but not answered yet: the NVT rules still hold.
        assert!(!protocol.local_enabled(BINARY) && !protocol.remote_enabled(BINARY));
        assert_eq!(encode(&protocol, b"a\rb"), b"a\r\0b".to_vec());
        // The answers are not answered again.
        let (_, reply) = receive(&mut protocol, &[IAC, DO, BINARY, IAC, WILL, BINARY]);
        assert!(reply.is_empty(), "{reply:?}");
        assert!(protocol.local_enabled(BINARY) && protocol.remote_enabled(BINARY));
        let payload = b"a\rb\r\nc\r\0d\r".to_vec();
        assert_eq!(encode(&protocol, &payload), payload);
        let (data, _) = receive(&mut protocol, &payload);
        assert_eq!(data, payload);
    }

    #[test]
    fn refused_binary_is_settled_as_off_and_not_asked_again() {
        let mut protocol = Protocol::new(80, 24);
        let _ = protocol.start();
        let (data, reply) = receive(&mut protocol, &[IAC, DONT, BINARY, IAC, WONT, BINARY]);
        assert!(data.is_empty());
        // A refusal of a request is its answer, not a request of its own.
        assert!(reply.is_empty(), "{reply:?}");
        assert!(!protocol.local_enabled(BINARY) && !protocol.remote_enabled(BINARY));
        assert!(
            protocol.start().is_empty(),
            "a refused option is not asked again"
        );
        let (_, reply) = receive(&mut protocol, &[IAC, DONT, BINARY, IAC, WONT, BINARY]);
        assert!(reply.is_empty(), "{reply:?}");
        // The NVT rules stay: typed Enter is padded and the padding is taken out.
        assert_eq!(encode(&protocol, b"ls\r"), b"ls\r\0".to_vec());
        let (data, _) = receive(&mut protocol, b"x\r\0y");
        assert_eq!(data, b"x\ry".to_vec());
        // The remote end may still change its mind later.
        let (_, reply) = receive(&mut protocol, &[IAC, WILL, BINARY]);
        assert_eq!(reply, vec![IAC, DO, BINARY]);
        assert!(protocol.remote_enabled(BINARY));
    }

    #[test]
    fn iac_is_doubled_on_the_way_out_and_undoubled_on_the_way_in() {
        let mut protocol = Protocol::new(80, 24);
        assert_eq!(encode(&protocol, &[1, IAC, 2]), vec![1, IAC, IAC, 2]);
        assert_eq!(escape_iac(&[IAC, IAC]), vec![IAC, IAC, IAC, IAC]);
        let all: Vec<u8> = (0..=255).collect();
        let (data, reply) = receive(&mut protocol, &escape_iac(&all));
        assert!(reply.is_empty());
        // No NUL follows a CR here, so every byte is data, 255 included.
        assert_eq!(data, all);
    }

    #[test]
    fn binary_data_round_trips_once_binary_is_agreed() {
        let mut protocol = Protocol::new(80, 24);
        let _ = receive(&mut protocol, &[IAC, DO, BINARY, IAC, WILL, BINARY]);
        let all: Vec<u8> = (0..=255).chain([b'\r', 0, b'\r']).collect();
        let wire = encode(&protocol, &all);
        assert_eq!(wire, escape_iac(&all), "binary mode adds no CR padding");
        let (data, _) = receive(&mut protocol, &wire);
        assert_eq!(data, all);
    }

    #[test]
    fn a_bare_carriage_return_is_padded_until_binary() {
        let protocol = Protocol::new(80, 24);
        assert_eq!(encode(&protocol, b"ls\r"), b"ls\r\0".to_vec());
        assert_eq!(encode(&protocol, b"a\r\nb"), b"a\r\nb".to_vec());
        let mut protocol = Protocol::new(80, 24);
        let (data, _) = receive(&mut protocol, b"x\r\0y\r\n");
        assert_eq!(data, b"x\ry\r\n".to_vec());
        // The padding NUL may arrive in the next read.
        let (data, _) = receive(&mut protocol, b"z\r");
        assert_eq!(data, b"z\r".to_vec());
        let (data, _) = receive(&mut protocol, b"\0w");
        assert_eq!(data, b"w".to_vec());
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
