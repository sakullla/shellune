//! The native desktop boundary (R18-R20, R23).
//!
//! Everything here runs the real engines: this crate's own RDP client (src/rdp)
//! and VNC client (src/vnc). No server is started here, so the peer is a scripted
//! TCP server that speaks exactly the bytes the test needs and nothing more. That is
//! enough to prove the parts this file owns - cancellation, close ordering, the
//! failure classification, the drive channel, a first frame with input, both
//! clipboard forms and reconnection - and it is *not* evidence that any particular
//! real server works. The endpoint matrix in tests/endpoints.rs is that evidence, and
//! it runs when its `SHELLUNE_*` endpoint variables are set.
//!
//! A protocol whose engine this build does not carry reports SKIP instead of a pass;
//! with `SHELLUNE_REQUIRE_NATIVE=1` a missing engine fails instead, so a broken build
//! cannot pass as a row of skips.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use shellune_desktop::probe::{self, DriveRequest};
use shellune_desktop::{
    AudioState, ClipboardEntry, DesktopClient, Error, Event, Failure, MemoryAudioSinkFactory,
    PointerButtons, Protocol, State, VncSecurity, backend_info, callback_panics, leaked_handles,
};

/// How long a scripted peer or a worker may take before the test calls it a hang.
const PATIENCE: Duration = Duration::from_secs(10);

fn backends_built() -> bool {
    let mut built = true;
    for protocol in [Protocol::Rdp, Protocol::Vnc] {
        match backend_info(protocol) {
            Ok(info) => eprintln!("backend {protocol:?}: {info}"),
            Err(Error::Unavailable(reason)) => {
                if std::env::var_os("SHELLUNE_REQUIRE_NATIVE").is_some_and(|value| value == "1") {
                    panic!(
                        "{protocol:?} is not built ({reason}), and SHELLUNE_REQUIRE_NATIVE=1 \
                         says it must be"
                    );
                }
                eprintln!("SKIP: {protocol:?} is not built here ({reason})");
                built = false;
            }
            Err(error) => panic!("backend info failed: {error}"),
        }
    }
    built
}

fn pump(
    client: &DesktopClient,
    timeout: Duration,
    mut done: impl FnMut(&Event) -> bool,
) -> Vec<Event> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        match client.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => {
                let stop = done(&event);
                seen.push(event);
                if stop {
                    break;
                }
            }
            Err(_) => continue,
        }
    }
    seen
}

fn states(events: &[Event]) -> Vec<State> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::State { state, .. } => Some(*state),
            _ => None,
        })
        .collect()
}

fn never_connected(events: &[Event]) {
    assert!(
        !states(events).contains(&State::Connected),
        "the session must not report Connected: {events:?}"
    );
}

// ---------------------------------------------------------------- scripted peer

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClientMessage {
    PixelFormat,
    Encodings(Vec<i32>),
    UpdateRequest {
        incremental: bool,
    },
    Key {
        keysym: u32,
        down: bool,
    },
    Pointer {
        x: u16,
        y: u16,
        mask: u8,
    },
    /// Classic RFB cut text: Latin-1 bytes.
    CutText(Vec<u8>),
    /// Extended clipboard: the action/format flags and, for Provide, the text.
    ExtendedCutText {
        flags: u32,
        text: Option<String>,
    },
    Other(u8),
}

/// The ExtendedClipboard pseudo-encoding, as the client lists it.
const EXTENDED_CLIPBOARD: i32 = 0xC0A1_E5CEu32 as i32;
const EXT_TEXT: u32 = 1;
const EXT_CAPS: u32 = 1 << 24;
const EXT_REQUEST: u32 = 1 << 25;
const EXT_PEEK: u32 = 1 << 26;
const EXT_NOTIFY: u32 = 1 << 27;
const EXT_PROVIDE: u32 = 1 << 28;

/// What the scripted peer puts on its clipboard.
#[derive(Clone, Copy)]
enum Cut {
    /// Sent as classic cut text right after ServerInit.
    Latin1(&'static [u8]),
}

/// What the scripted peer does once a socket is accepted.
#[derive(Clone)]
enum Script {
    /// Accept and say nothing: the client must be able to cancel.
    Silent,
    /// Announce only these security types, then wait for the client's choice.
    SecurityTypes(Vec<u8>),
    /// Complete a 3.8 handshake and serve one raw frame, then keep reading input.
    /// With `extended`, the peer answers a client that lists the ExtendedClipboard
    /// encoding with its capabilities, like a server that supports it.
    Session {
        width: u16,
        height: u16,
        pixel: [u8; 4],
        clipboard: Option<Cut>,
        extended: bool,
    },
    /// Serve one handshake, then close the connection as soon as the client asks
    /// for its first frame; the next accept serves that frame. This is the shape a
    /// dropped session has from the client's side.
    DropsFirstSession {
        width: u16,
        height: u16,
        pixel: [u8; 4],
    },
}

struct Scripted {
    port: u16,
    messages: Arc<Mutex<Vec<ClientMessage>>>,
    accepted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Scripted {
    fn start(script: Script) -> Scripted {
        Self::start_after(script, Duration::ZERO)
    }

    fn start_after(script: Script, delay: Duration) -> Scripted {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the scripted peer");
        let port = listener.local_addr().expect("peer address").port();
        let messages = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::new(AtomicBool::new(false));

        let log = Arc::clone(&messages);
        let saw = Arc::clone(&accepted);
        let thread = thread::spawn(move || {
            // The first connection of DropsFirstSession is the one that is dropped.
            let mut dropped = false;
            // Like a real server, accept as many connections as the client opens: a
            // reconnecting client dials again.
            while let Ok((stream, _)) = listener.accept() {
                saw.store(true, Ordering::SeqCst);
                thread::sleep(delay);
                let _ = stream.set_nodelay(true);
                match script.clone() {
                    Script::Silent => {
                        // Hold the connection open and answer nothing until the client
                        // gives up or the test drops the listener.
                        let mut sink = stream;
                        let mut buffer = [0u8; 64];
                        while matches!(sink.read(&mut buffer), Ok(size) if size > 0) {}
                    }
                    Script::SecurityTypes(types) => {
                        let mut stream = stream;
                        let _ = stream.set_read_timeout(Some(PATIENCE));
                        let _ = stream.write_all(b"RFB 003.008\n");
                        let mut version = [0u8; 12];
                        if stream.read_exact(&mut version).is_err() {
                            continue;
                        }
                        let mut announcement = vec![types.len() as u8];
                        announcement.extend_from_slice(&types);
                        let _ = stream.write_all(&announcement);
                        let mut choice = [0u8; 1];
                        let _ = stream.read_exact(&mut choice);
                    }
                    Script::Session {
                        width,
                        height,
                        pixel,
                        clipboard,
                        extended,
                    } => {
                        // One session per test: after it ends there is nothing left to
                        // serve, and a second accept would only hide client bugs.
                        let peer = Peer {
                            width,
                            height,
                            pixel,
                            clipboard,
                            extended,
                        };
                        serve_session(stream, peer, Arc::clone(&log), false);
                        return;
                    }
                    Script::DropsFirstSession {
                        width,
                        height,
                        pixel,
                    } => {
                        let peer = Peer {
                            width,
                            height,
                            pixel,
                            clipboard: None,
                            extended: false,
                        };
                        if dropped {
                            // The second connection is served normally, and the test
                            // ends when the client closes it.
                            serve_session(stream, peer, Arc::clone(&log), false);
                            return;
                        }
                        dropped = true;
                        serve_session(stream, peer, Arc::clone(&log), true);
                    }
                }
            }
        });

        Scripted {
            port,
            messages,
            accepted,
            thread: Some(thread),
        }
    }

    fn messages(&self) -> Vec<ClientMessage> {
        self.messages.lock().expect("message log").clone()
    }

    fn wait_for(&self, wanted: ClientMessage) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if self.messages().contains(&wanted) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        // The peer thread owns its socket and exits on its own read timeout, so the
        // test detaches it rather than blocking on a server it just cancelled.
        let _ = self.thread.take();
    }
}

fn read_message(stream: &mut TcpStream, message_type: u8) -> Option<ClientMessage> {
    match message_type {
        0 => {
            let mut padding = [0u8; 19];
            stream.read_exact(&mut padding).ok()?;
            Some(ClientMessage::PixelFormat)
        }
        2 => {
            let mut header = [0u8; 3];
            stream.read_exact(&mut header).ok()?;
            let count = u16::from_be_bytes([header[1], header[2]]) as usize;
            if count > 256 {
                return None;
            }
            let mut raw = vec![0u8; count * 4];
            stream.read_exact(&mut raw).ok()?;
            let encodings = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| i32::from_be_bytes(*chunk))
                .collect();
            Some(ClientMessage::Encodings(encodings))
        }
        3 => {
            let mut rest = [0u8; 9];
            stream.read_exact(&mut rest).ok()?;
            Some(ClientMessage::UpdateRequest {
                incremental: rest[0] != 0,
            })
        }
        4 => {
            let mut rest = [0u8; 7];
            stream.read_exact(&mut rest).ok()?;
            Some(ClientMessage::Key {
                down: rest[0] != 0,
                keysym: u32::from_be_bytes([rest[3], rest[4], rest[5], rest[6]]),
            })
        }
        5 => {
            let mut rest = [0u8; 5];
            stream.read_exact(&mut rest).ok()?;
            Some(ClientMessage::Pointer {
                mask: rest[0],
                x: u16::from_be_bytes([rest[1], rest[2]]),
                y: u16::from_be_bytes([rest[3], rest[4]]),
            })
        }
        6 => {
            let mut header = [0u8; 7];
            stream.read_exact(&mut header).ok()?;
            let length = i32::from_be_bytes([header[3], header[4], header[5], header[6]]);
            let size = length.unsigned_abs() as usize;
            if size > 1 << 21 {
                return None;
            }
            let mut payload = vec![0u8; size];
            stream.read_exact(&mut payload).ok()?;
            if length >= 0 {
                return Some(ClientMessage::CutText(payload));
            }
            // Extended clipboard: flags, then for Provide a zlib stream holding a
            // big-endian size and the NUL-terminated text.
            let flags = u32::from_be_bytes(payload.get(..4)?.try_into().ok()?);
            let mut text = None;
            if flags & EXT_CAPS == 0 && flags & EXT_PROVIDE != 0 {
                let plain = zlib_inflate(&payload[4..])?;
                let declared = u32::from_be_bytes(plain.get(..4)?.try_into().ok()?) as usize;
                let mut body = plain.get(4..4 + declared)?.to_vec();
                while body.last() == Some(&0) {
                    body.pop();
                }
                text = Some(String::from_utf8(body).ok()?);
            }
            Some(ClientMessage::ExtendedCutText { flags, text })
        }
        other => Some(ClientMessage::Other(other)),
    }
}

struct Peer {
    width: u16,
    height: u16,
    pixel: [u8; 4],
    clipboard: Option<Cut>,
    extended: bool,
}

/// A server cut text message with a negative length: the extended clipboard form.
fn extended_message(flags: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = flags.to_be_bytes().to_vec();
    payload.extend_from_slice(body);
    let mut message = vec![3u8, 0, 0, 0];
    message.extend_from_slice(&(-(payload.len() as i32)).to_be_bytes());
    message.extend_from_slice(&payload);
    message
}

fn start_vnc_session(stream: &mut TcpStream, width: u16, height: u16) -> std::io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.write_all(b"RFB 003.008\n")?;
    let mut version = [0u8; 12];
    stream.read_exact(&mut version)?;
    // Security: one type, None.
    stream.write_all(&[1u8, 1u8])?;
    let mut choice = [0u8; 1];
    stream.read_exact(&mut choice)?;
    // SecurityResult 0 = OK, then ClientInit.
    stream.write_all(&[0u8, 0u8, 0u8, 0u8])?;
    let mut client_init = [0u8; 1];
    stream.read_exact(&mut client_init)?;

    let mut server_init = Vec::new();
    server_init.extend_from_slice(&width.to_be_bytes());
    server_init.extend_from_slice(&height.to_be_bytes());
    // Pixel format: 32bpp, depth 24, little endian, true colour, shifts 16/8/0.
    server_init.extend_from_slice(&[32, 24, 0, 1]);
    for value in [255u16, 255, 255] {
        server_init.extend_from_slice(&value.to_be_bytes());
    }
    for shift in [16u8, 8, 0] {
        server_init.push(shift);
    }
    server_init.extend_from_slice(&[0, 0, 0]);
    let name = b"shellune-scripted";
    server_init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    server_init.extend_from_slice(name);
    stream.write_all(&server_init)
}

fn serve_session(
    mut stream: TcpStream,
    peer: Peer,
    log: Arc<Mutex<Vec<ClientMessage>>>,
    drop_at_first_request: bool,
) {
    let Peer {
        width,
        height,
        pixel,
        clipboard,
        extended,
    } = peer;
    if start_vnc_session(&mut stream, width, height).is_err() {
        return;
    }

    if let Some(Cut::Latin1(bytes)) = clipboard {
        let mut cut = vec![3u8, 0, 0, 0];
        cut.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        cut.extend_from_slice(bytes);
        let _ = stream.write_all(&cut);
    }

    loop {
        let mut header = [0u8; 1];
        match stream.read_exact(&mut header) {
            Ok(()) => {}
            Err(_) => return,
        }
        let Some(message) = read_message(&mut stream, header[0]) else {
            return;
        };
        let served_frame = matches!(message, ClientMessage::UpdateRequest { incremental: false });
        let wants_extended = extended
            && matches!(&message, ClientMessage::Encodings(list) if list.contains(&EXTENDED_CLIPBOARD));
        log.lock().expect("message log").push(message);
        if wants_extended {
            // Capabilities: text, every action, and the largest text accepted.
            let caps = extended_message(
                EXT_CAPS | EXT_TEXT | EXT_REQUEST | EXT_PEEK | EXT_NOTIFY | EXT_PROVIDE,
                &(1u32 << 20).to_be_bytes(),
            );
            if stream.write_all(&caps).is_err() {
                return;
            }
        }
        if served_frame && drop_at_first_request {
            // Close the way a server whose session ends does: the client sees EOF
            // and has to dial again.
            return;
        }
        if served_frame {
            let mut update = vec![0u8, 0];
            update.extend_from_slice(&1u16.to_be_bytes());
            for value in [0u16, 0] {
                update.extend_from_slice(&value.to_be_bytes());
            }
            for value in [width, height] {
                update.extend_from_slice(&value.to_be_bytes());
            }
            update.extend_from_slice(&0i32.to_be_bytes()); // Raw encoding
            for _ in 0..(width as usize * height as usize) {
                update.extend_from_slice(&pixel);
            }
            if stream.write_all(&update).is_err() {
                return;
            }
        }
    }
}

// ------------------------------------------------------------------- zlib

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u32,
    count: u32,
}

impl Bits<'_> {
    fn take(&mut self, n: u32) -> Option<u32> {
        while self.count < n {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buffer |= u32::from(byte) << self.count;
            self.count += 8;
        }
        let value = self.buffer & ((1u32 << n) - 1);
        self.buffer = self.buffer.checked_shr(n).unwrap_or(0);
        self.count -= n;
        Some(value)
    }
}

struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Huffman {
        let mut count = [0u16; 16];
        for &len in lengths {
            count[len as usize] += 1;
        }
        count[0] = 0;
        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbol[offsets[len as usize] as usize] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Huffman { count, symbol }
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= bits.take(1)? as i32;
            let count = i32::from(self.count[len]);
            if code - count < first {
                return self.symbol.get((index + code - first) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

/// Enough of RFC 1950/1951 to read the deflate stream an extended-clipboard text
/// arrives in: stored, fixed and dynamic blocks, ending at a final block or at the
/// end of a stream that was only sync-flushed.
fn zlib_inflate(data: &[u8]) -> Option<Vec<u8>> {
    const LBASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEXT: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DBASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DEXT: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut bits = Bits {
        data: data.get(2..)?,
        pos: 0,
        buffer: 0,
        count: 0,
    };
    let mut out: Vec<u8> = Vec::new();
    while let Some(last) = bits.take(1) {
        match bits.take(2)? {
            0 => {
                bits.buffer = 0;
                bits.count = 0;
                let header = bits.data.get(bits.pos..bits.pos + 4)?;
                let len = u16::from_le_bytes([header[0], header[1]]) as usize;
                bits.pos += 4;
                out.extend_from_slice(bits.data.get(bits.pos..bits.pos + len)?);
                bits.pos += len;
            }
            kind @ (1 | 2) => {
                let (lit, dist) =
                    if kind == 1 {
                        let mut lengths = [0u8; 288];
                        lengths[..144].fill(8);
                        lengths[144..256].fill(9);
                        lengths[256..280].fill(7);
                        lengths[280..].fill(8);
                        (Huffman::new(&lengths), Huffman::new(&[5u8; 30]))
                    } else {
                        let nlen = bits.take(5)? as usize + 257;
                        let ndist = bits.take(5)? as usize + 1;
                        let ncode = bits.take(4)? as usize + 4;
                        let mut code_lengths = [0u8; 19];
                        for &index in ORDER.iter().take(ncode) {
                            code_lengths[index] = bits.take(3)? as u8;
                        }
                        let codes = Huffman::new(&code_lengths);
                        let mut lengths = Vec::with_capacity(nlen + ndist);
                        while lengths.len() < nlen + ndist {
                            match codes.decode(&mut bits)? {
                                sym @ 0..=15 => lengths.push(sym as u8),
                                16 => {
                                    let previous = *lengths.last()?;
                                    for _ in 0..3 + bits.take(2)? {
                                        lengths.push(previous);
                                    }
                                }
                                17 => lengths
                                    .extend(std::iter::repeat_n(0, 3 + bits.take(3)? as usize)),
                                _ => lengths
                                    .extend(std::iter::repeat_n(0, 11 + bits.take(7)? as usize)),
                            }
                        }
                        (
                            Huffman::new(&lengths[..nlen]),
                            Huffman::new(&lengths[nlen..nlen + ndist]),
                        )
                    };
                loop {
                    let sym = lit.decode(&mut bits)? as usize;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let index = sym - 257;
                        let len = *LBASE.get(index)? as usize
                            + bits.take(u32::from(*LEXT.get(index)?))? as usize;
                        let code = dist.decode(&mut bits)? as usize;
                        let back = *DBASE.get(code)? as usize
                            + bits.take(u32::from(*DEXT.get(code)?))? as usize;
                        let start = out.len().checked_sub(back)?;
                        for i in 0..len {
                            out.push(out[start + i]);
                        }
                    }
                }
            }
            _ => return None,
        }
        if last == 1 {
            break;
        }
    }
    Some(out)
}

fn texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Clipboard { entries } => entries
                .iter()
                .find_map(|entry| entry.as_text())
                .map(str::to_owned),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------------ tests

/// A session the server drops before its first frame is dialled once more, and
/// the second attempt draws. The client reports the drop as Connecting with the
/// reason that says what happened, so a pane can show it rather than a hang.
#[test]
fn a_vnc_session_dropped_before_its_first_frame_is_reconnected_once() {
    if !backends_built() {
        return;
    }
    let peer = Scripted::start(Script::DropsFirstSession {
        width: 2,
        height: 2,
        pixel: [3, 4, 5, 0],
    });
    let client = connect_vnc(&peer, false);
    let events = pump(&client, PATIENCE, |event| {
        matches!(event, Event::Frame { .. })
    });
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::State {
                state: State::Connecting,
                reason,
                ..
            } if reason.contains("reconnecting")
        )),
        "the drop is reported before the second attempt: {events:?}"
    );
    assert_eq!(
        states(&events)
            .iter()
            .filter(|state| **state == State::Connected)
            .count(),
        2,
        "both attempts reached a live session: {events:?}"
    );
    let frame = events
        .iter()
        .find_map(|event| match event {
            Event::Frame { pixels, .. } => Some(pixels.clone()),
            _ => None,
        })
        .expect("the second session drew");
    assert_eq!(frame.len(), 2 * 2 * 4);
    drop(client);
    assert_eq!(leaked_handles(), 0);
}

#[test]
fn an_unsupported_vnc_security_type_fails_instead_of_downgrading() {
    if !backends_built() {
        return;
    }
    // 18 is TLS. A build that cannot offer TLS must refuse the session, not fall
    // back to an unencrypted one and not report Connected.
    let peer = Scripted::start(Script::SecurityTypes(vec![18]));
    let mut client = DesktopClient::new(Protocol::Vnc).expect("client");
    client.set_server("127.0.0.1", peer.port).expect("server");
    client
        .set_vnc_security(VncSecurity::DEFAULT)
        .expect("security mask");
    client.connect().expect("connect starts");

    let events = pump(&client, PATIENCE, |event| {
        matches!(
            event,
            Event::State {
                state: State::Failed(_),
                ..
            }
        )
    });
    never_connected(&events);
    assert_eq!(
        states(&events).last(),
        Some(&State::Failed(Failure::UnsupportedSecurity)),
        "{events:?}"
    );
}

// -------------------------------------------- RDP drive (rdpdr channel)

const IRP_MJ_CREATE: u32 = 0x00;
const IRP_MJ_CLOSE: u32 = 0x02;
const IRP_MJ_SET_INFORMATION: u32 = 0x06;
const IRP_MJ_DIRECTORY_CONTROL: u32 = 0x0C;
const IRP_MN_QUERY_DIRECTORY: u32 = 0x01;
const FILE_RENAME_INFORMATION: u32 = 10;
const FILE_DISPOSITION_INFORMATION: u32 = 13;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_DELETE_ON_CLOSE: u32 = 0x0000_1000;
const STATUS_SUCCESS: u32 = 0;
const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;

fn wide_path(path: &str) -> Vec<u8> {
    let mut bytes: Vec<u8> = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

/// DR_DRIVE_CREATE_REQ after the common header ([MS-RDPEFS] 2.2.1.4.1).
fn create_request(path: &str, disposition: u32, options: u32) -> Vec<u8> {
    let name = wide_path(path);
    let mut body = Vec::new();
    body.extend_from_slice(&0x0013_019Fu32.to_le_bytes()); // DesiredAccess: read, write, delete
    body.extend_from_slice(&0u64.to_le_bytes()); // AllocationSize
    body.extend_from_slice(&0u32.to_le_bytes()); // FileAttributes
    body.extend_from_slice(&7u32.to_le_bytes()); // SharedAccess
    body.extend_from_slice(&disposition.to_le_bytes());
    body.extend_from_slice(&options.to_le_bytes());
    body.extend_from_slice(&(name.len() as u32).to_le_bytes());
    body.extend_from_slice(&name);
    body
}

/// DR_DRIVE_QUERY_DIRECTORY_REQ after the common header: the first query of a
/// listing, or a continuation of one.
fn query_directory_page(path: &str, initial: bool) -> Vec<u8> {
    let name = wide_path(path);
    let mut body = Vec::new();
    body.extend_from_slice(&3u32.to_le_bytes()); // FileBothDirectoryInformation
    body.push(u8::from(initial)); // InitialQuery
    body.extend_from_slice(&(name.len() as u32).to_le_bytes());
    body.extend_from_slice(&[0u8; 23]);
    body.extend_from_slice(&name);
    body
}

/// DR_DRIVE_SET_INFORMATION_REQ with FILE_RENAME_INFORMATION after the common header.
fn rename_request(target: &str) -> Vec<u8> {
    let name = wide_path(target);
    let mut buffer = vec![0u8, 0]; // ReplaceIfExists, RootDirectory
    buffer.extend_from_slice(&(name.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&name);
    let mut body = Vec::new();
    body.extend_from_slice(&FILE_RENAME_INFORMATION.to_le_bytes());
    body.extend_from_slice(&(buffer.len() as u32).to_le_bytes());
    body.extend_from_slice(&[0u8; 24]);
    body.extend_from_slice(&buffer);
    body
}

fn create(body: &[u8]) -> DriveRequest<'_> {
    DriveRequest {
        major: IRP_MJ_CREATE,
        minor: 0,
        on_file: false,
        body,
    }
}

fn query(body: &[u8]) -> DriveRequest<'_> {
    DriveRequest {
        major: IRP_MJ_DIRECTORY_CONTROL,
        minor: IRP_MN_QUERY_DIRECTORY,
        on_file: true,
        body,
    }
}

/// The statuses the drive channel answers `requests` with.
fn drive(base: &str, requests: &[DriveRequest<'_>]) -> Vec<u32> {
    probe::rdp_drive_requests(base, requests).expect("the RDP backend is built")
}

/// The statuses and the data each answer carried.
fn drive_replies(base: &str, requests: &[DriveRequest<'_>]) -> Vec<(u32, Vec<u8>)> {
    probe::rdp_drive_replies(base, requests).expect("the RDP backend is built")
}

/// The names in one FILE_BOTH_DIR_INFORMATION page, following NextEntryOffset.
fn entry_names(data: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = 0usize;
    while at + 94 <= data.len() {
        let next = u32::from_le_bytes(data[at..at + 4].try_into().expect("offset")) as usize;
        let length =
            u32::from_le_bytes(data[at + 60..at + 64].try_into().expect("length")) as usize;
        let start = at + 94;
        let end = start + length;
        assert!(end <= data.len(), "entry name runs past the page");
        let units: Vec<u16> = data[start..end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        names.push(String::from_utf16_lossy(&units));
        if next == 0 {
            break;
        }
        at += next;
    }
    names
}

/// What one create request is answered with.
fn open_status(base: &str, path: &str, disposition: u32, options: u32) -> u32 {
    let body = create_request(path, disposition, options);
    drive(base, &[create(&body)])[0]
}

/// Makes `link` a link to the folder `target`: a junction on Windows, which needs no
/// privilege unlike a symbolic link, and a symbolic link elsewhere.
fn link_folder(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(made.status.success(), "mklink /J: {made:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("symbolic link to the folder");
}

/// Removes a link made by `link_folder`, never what it points at.
fn unlink_folder(link: &std::path::Path) {
    #[cfg(windows)]
    let _ = std::fs::remove_dir(link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(link);
}

/// Makes `link` a symbolic link to the file `target`; false when this account may not.
fn link_file(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, link);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link);
    made.is_ok()
}

// ------------------------------------------------------- RDP clipboard channel
//
// These run the session's own cliprdr code over canned messages. They prove what
// goes on the wire and what the event stream receives, without a server.

const CF_UNICODETEXT: u16 = 13;

fn utf16(text: &str) -> Vec<u8> {
    let mut bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

/// The CLIPRDR messages inside one session reply, as (kind, flags, data).
fn cliprdr_replies(bytes: &[u8]) -> Vec<(u16, u16, Vec<u8>)> {
    let mut replies = Vec::new();
    let mut message = Vec::new();
    let mut at = 0usize;
    while at + 4 <= bytes.len() && bytes[at] == 3 {
        let total = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if total < 11 || at + total > bytes.len() {
            break;
        }
        // TPKT (4) + X.224 data header (3) + MCS SendDataRequest (0x64).
        let mcs = &bytes[at + 7..at + total];
        if mcs.first() != Some(&0x64) || mcs.len() < 7 {
            break;
        }
        let mut index = 5usize;
        if mcs[index] != 0x70 {
            break;
        }
        index += 1;
        let mut length = usize::from(mcs[index]);
        index += 1;
        if length & 0x80 != 0 {
            length = ((length & 0x7f) << 8) | usize::from(mcs[index]);
            index += 1;
        }
        if index + length > mcs.len() {
            break;
        }
        let chunk = &mcs[index..index + length];
        let channel_len = u32::from_le_bytes(chunk[..4].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        if flags & 1 != 0 {
            message.clear();
        }
        assert!(chunk.len() <= 1608);
        message.extend_from_slice(&chunk[8..]);
        if flags & 2 != 0 {
            assert_eq!(message.len(), channel_len);
            let kind = u16::from_le_bytes(message[..2].try_into().unwrap());
            let flags = u16::from_le_bytes(message[2..4].try_into().unwrap());
            let n = u32::from_le_bytes(message[4..8].try_into().unwrap()) as usize;
            assert_eq!(message.len(), 8 + n);
            replies.push((kind, flags, message[8..].to_vec()));
        }
        at += total;
    }
    replies
}

fn short_formats(ids: &[u16]) -> Vec<u8> {
    ids.iter()
        .flat_map(|id| {
            let mut record = [0u8; 36];
            record[..4].copy_from_slice(&u32::from(*id).to_le_bytes());
            record
        })
        .collect()
}

/// The answer to that request becomes one clipboard event; an incoming request is
/// served from what the last local copy offered.
#[test]
fn an_rdp_clipboard_answer_becomes_one_event_and_a_request_is_served() {
    // A remote copy is announced, requested, and only then answered.
    let copy = short_formats(&[CF_UNICODETEXT]);
    let (events, _) = probe::rdp_clipboard_receive(
        &[],
        &[(0x0002, 0, copy), (0x0005, 0x0001, utf16("remote\r\ntext"))],
    );
    assert_eq!(
        events,
        [Event::Clipboard {
            entries: vec![ClipboardEntry::text("remote\r\ntext")]
        }]
    );

    let offered = [ClipboardEntry::text("local")];
    let request = u32::from(CF_UNICODETEXT).to_le_bytes().to_vec();
    let (_, replies) = probe::rdp_clipboard_receive(&offered, &[(0x0004, 0, request)]);
    let messages = cliprdr_replies(&replies);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, 0x0005, "CB_FORMAT_DATA_RESPONSE");
    assert_eq!(messages[0].1, 0x0001, "CB_RESPONSE_OK");
    assert_eq!(messages[0].2, utf16("local"));
}

/// A mapped folder with a junction in it that points outside. Through the drive
/// channel this crate serves (crates/desktop/src/rdp/drive.rs):
/// the server can use the folder, and nothing that resolves through the junction -
/// opening, creating, deleting, listing, or moving something into it - reaches the
/// place it points at (R5).
#[test]
fn the_drive_channel_keeps_the_server_inside_the_mapped_folder() {
    if !backends_built() {
        return;
    }
    let root = std::env::temp_dir().join(format!("shellune-confine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = root.join("mapped");
    let outside = root.join("outside");
    std::fs::create_dir_all(base.join("inside")).expect("mapped folder");
    std::fs::create_dir_all(&outside).expect("outside folder");
    std::fs::write(outside.join("secret.txt"), b"secret").expect("outside file");
    std::fs::write(base.join("f.txt"), b"mine").expect("inside file");
    link_folder(&outside, &base.join("out"));
    let base_text = base.to_str().expect("utf-8 temp path").to_owned();
    let open = |path: &str| open_status(&base_text, path, FILE_OPEN, 0);
    // Windows and a default macOS volume ignore case; a Linux file system does not,
    // and there a differently spelled name is simply another, missing, file.
    let case_blind = base.join("F.TXT").exists();

    // Ordinary use of the folder is served.
    for path in ["\\", "\\f.txt", "/f.txt", "\\inside"] {
        assert_eq!(open(path), STATUS_SUCCESS, "{path:?} is inside");
    }
    if case_blind {
        assert_eq!(open("\\F.TXT"), STATUS_SUCCESS, "\\F.TXT is inside");
    }
    // Through the link: refused, however it is spelled.
    for path in [
        "\\out",
        "\\out\\secret.txt",
        "/out/secret.txt",
        "\\\\out\\\\secret.txt",
    ] {
        assert_eq!(
            open(path),
            STATUS_ACCESS_DENIED,
            "{path:?} resolves outside"
        );
    }
    if case_blind {
        assert_eq!(open("\\OUT\\SECRET.TXT"), STATUS_ACCESS_DENIED);
    } else {
        assert_ne!(open("\\OUT\\SECRET.TXT"), STATUS_SUCCESS);
    }
    // The ".." refusal still holds, and a device name never opens.
    for path in [
        "\\inside\\..\\out\\secret.txt",
        "\\..\\outside\\secret.txt",
        "\\CON",
    ] {
        assert_ne!(open(path), STATUS_SUCCESS, "{path:?}");
    }

    // Creating through the junction: refused, and nothing appears outside.
    assert_eq!(
        open_status(&base_text, "\\out\\new.txt", FILE_CREATE, 0),
        STATUS_ACCESS_DENIED
    );
    assert!(!outside.join("new.txt").exists());
    assert_eq!(
        open_status(
            &base_text,
            "\\out\\newdir",
            FILE_CREATE,
            FILE_DIRECTORY_FILE
        ),
        STATUS_ACCESS_DENIED
    );
    assert!(!outside.join("newdir").exists());
    // ...while inside it works.
    assert_eq!(
        open_status(&base_text, "\\inside\\new.txt", FILE_CREATE, 0),
        STATUS_SUCCESS
    );
    assert!(base.join("inside").join("new.txt").exists());

    // Delete on close: a refused open deletes nothing; inside, the file goes when
    // it closes.
    assert_eq!(
        open_status(
            &base_text,
            "\\out\\secret.txt",
            FILE_OPEN,
            FILE_DELETE_ON_CLOSE
        ),
        STATUS_ACCESS_DENIED
    );
    assert!(
        outside.join("secret.txt").exists(),
        "the outside file survives"
    );
    assert_eq!(
        open_status(
            &base_text,
            "\\inside\\new.txt",
            FILE_OPEN,
            FILE_DELETE_ON_CLOSE
        ),
        STATUS_SUCCESS
    );
    assert!(!base.join("inside").join("new.txt").exists());

    // Listing: a directory inside is listed, the one behind the junction is not.
    let root_dir = create_request("\\", FILE_OPEN, FILE_DIRECTORY_FILE);
    let list = |pattern: &str| {
        let query = query_directory_page(pattern, true);
        drive(
            &base_text,
            &[
                create(&root_dir),
                DriveRequest {
                    major: IRP_MJ_DIRECTORY_CONTROL,
                    minor: IRP_MN_QUERY_DIRECTORY,
                    on_file: true,
                    body: &query,
                },
            ],
        )
    };
    assert_eq!(list("\\inside\\*"), [STATUS_SUCCESS, STATUS_SUCCESS]);
    assert_eq!(list("\\out\\*"), [STATUS_SUCCESS, STATUS_ACCESS_DENIED]);

    // Renaming: never into the junction; within the folder, as usual.
    let file = create_request("\\f.txt", FILE_OPEN, 0);
    let rename = |target: &str| {
        let body = rename_request(target);
        drive(
            &base_text,
            &[
                create(&file),
                DriveRequest {
                    major: IRP_MJ_SET_INFORMATION,
                    minor: 0,
                    on_file: true,
                    body: &body,
                },
            ],
        )
    };
    assert_eq!(
        rename("\\out\\moved.txt"),
        [STATUS_SUCCESS, STATUS_ACCESS_DENIED]
    );
    assert!(!outside.join("moved.txt").exists());
    assert!(base.join("f.txt").exists());
    assert_eq!(
        rename("\\inside\\moved.txt"),
        [STATUS_SUCCESS, STATUS_SUCCESS]
    );
    assert!(base.join("inside").join("moved.txt").exists());

    // A symbolic link is refused like the junction, where this account may make one.
    if link_file(&outside.join("secret.txt"), &base.join("link.txt")) {
        assert_eq!(open("\\link.txt"), STATUS_ACCESS_DENIED);
    }

    // The link itself goes, its target stays.
    unlink_folder(&base.join("out"));
    assert!(outside.join("secret.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

fn connect_vnc(peer: &Scripted, clipboard: bool) -> DesktopClient {
    let mut client = DesktopClient::new(Protocol::Vnc).expect("client");
    client.set_server("127.0.0.1", peer.port).expect("server");
    client.set_size(2, 2).expect("size");
    client.set_clipboard(clipboard).expect("clipboard switch");
    client.connect().expect("connect starts");
    client
}

fn cut_texts(peer: &Scripted) -> Vec<ClientMessage> {
    peer.messages()
        .into_iter()
        .filter(|message| {
            matches!(
                message,
                ClientMessage::CutText(_) | ClientMessage::ExtendedCutText { .. }
            )
        })
        .collect()
}

/// Sharing off: the client does not ask for the extension, drops the server's cut
/// text, and refuses to send.
#[test]
fn a_vnc_session_with_clipboard_off_neither_sends_nor_receives() {
    if !backends_built() {
        return;
    }
    let peer = Scripted::start(Script::Session {
        width: 2,
        height: 2,
        pixel: [9, 9, 9, 0],
        clipboard: Some(Cut::Latin1(b"secret")),
        extended: true,
    });
    let client = connect_vnc(&peer, false);
    let mut events = pump(&client, PATIENCE, |event| {
        matches!(event, Event::Frame { .. })
    });
    events.extend(pump(&client, Duration::from_millis(500), |_| false));
    assert!(states(&events).contains(&State::Connected), "{events:?}");
    assert!(texts(&events).is_empty(), "nothing received: {events:?}");
    assert!(matches!(
        client.clipboard("local"),
        Err(Error::Unavailable(_))
    ));
    assert!(
        !peer.messages().iter().any(
            |message| matches!(message, ClientMessage::Encodings(list) if list.contains(&EXTENDED_CLIPBOARD))
        ),
        "the extension was not requested: {:?}",
        peer.messages()
    );
    assert!(cut_texts(&peer).is_empty(), "{:?}", peer.messages());
}

/// Covers a clipboard and first frame buffered together. The worker must consume
/// library-buffered bytes without waiting for another socket notification.
#[test]
fn a_scripted_vnc_peer_delivers_a_frame_clipboard_and_accepts_input() {
    if !backends_built() {
        return;
    }
    let pixel = [0x11u8, 0x22, 0x33, 0x00];
    let peer = Scripted::start(Script::Session {
        width: 4,
        height: 3,
        pixel,
        clipboard: Some(Cut::Latin1(b"from the peer")),
        extended: false,
    });

    let mut client = DesktopClient::new(Protocol::Vnc).expect("client");
    client.set_server("127.0.0.1", peer.port).expect("server");
    client.set_size(4, 3).expect("size");
    client.connect().expect("connect starts");

    let events = pump(&client, PATIENCE, |event| {
        matches!(event, Event::Frame { .. })
    });
    assert!(
        states(&events).contains(&State::Connected),
        "the handshake completed: {events:?}"
    );

    let frame = events
        .iter()
        .find_map(|event| match event {
            Event::Frame {
                width,
                height,
                pixels,
                stride,
                desktop_width,
                ..
            } => Some((*width, *height, pixels.clone(), *stride, *desktop_width)),
            _ => None,
        })
        .expect("a frame arrived");
    assert_eq!(frame.0, 4);
    assert_eq!(frame.1, 3);
    assert_eq!(frame.3, 16, "four pixels of four bytes per row");
    assert_eq!(frame.4, 4, "the desktop is four pixels wide");
    assert_eq!(frame.2.len(), 4 * 3 * 4);
    for chunk in frame.2.as_chunks::<4>().0 {
        assert_eq!(chunk, &pixel, "BGRA bytes as the peer sent them");
    }

    // Text clipboard from the peer, whether it arrived before or after the frame.
    let mut clipboard = events.clone();
    clipboard.extend(pump(&client, Duration::from_secs(2), |event| {
        matches!(event, Event::Clipboard { .. })
    }));
    assert!(
        clipboard
            .iter()
            .any(|event| texts(std::slice::from_ref(event)) == ["from the peer"]),
        "clipboard text: {clipboard:?}"
    );

    // A frame can arrive while the handshake is still finishing, so wait for the
    // state the input path requires before sending anything.
    // `pump` consumed Connected above. `state()` is a cache maintained only by
    // track_state(), so waiting for it here would wait for an already-read event.

    // Input: the keysym form for VNC, and a pointer position with a left press.
    // A first frame may already have arrived while the handshake was finishing, so the
    // input calls wait for the connected state the shim requires instead of assuming
    // the event order.
    let deadline = Instant::now() + PATIENCE;
    loop {
        match client.key(0, 0x61, true, false) {
            Ok(()) => break,
            Err(_) if Instant::now() < deadline => {
                client.track_state();
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("key down never became valid: {error}"),
        }
    }
    client.key(0, 0x61, false, false).expect("key up");
    client.pointer(2, 1, PointerButtons::LEFT).expect("pointer");
    assert!(
        peer.wait_for(ClientMessage::Key {
            keysym: 0x61,
            down: true
        }),
        "the peer saw the key press: {:?}",
        peer.messages()
    );
    assert!(
        peer.wait_for(ClientMessage::Pointer {
            x: 2,
            y: 1,
            mask: 1
        }),
        "the peer saw the pointer: {:?}",
        peer.messages()
    );
    assert!(
        peer.messages()
            .iter()
            .any(|message| matches!(message, ClientMessage::Encodings(_))),
        "the client asked for encodings: {:?}",
        peer.messages()
    );

    // Closing a live session must stop the worker and release the handle.
    drop(client);
    assert_eq!(leaked_handles(), 0);
}

#[test]
fn a_panicking_consumer_callback_cannot_unwind_into_the_library() {
    if !backends_built() {
        return;
    }
    let peer = Scripted::start(Script::Session {
        width: 2,
        height: 2,
        pixel: [0x40, 0x50, 0x60, 0x00],
        clipboard: None,
        extended: false,
    });

    let before = callback_panics();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let first = Arc::new(AtomicBool::new(true));
    let mut client = DesktopClient::with_handler(Protocol::Vnc, move |event| {
        if matches!(event, Event::State { .. }) && first.swap(false, Ordering::SeqCst) {
            // Exactly the failure mode the trampoline has to absorb. One state event is
            // guaranteed, unlike a frame from this fixture.
            panic!("a consumer callback panicked on purpose");
        }
        record.lock().expect("record").push(event);
    })
    .expect("client");
    client.set_server("127.0.0.1", peer.port).expect("server");
    client.set_size(2, 2).expect("size");
    client.connect().expect("connect starts");

    let deadline = Instant::now() + PATIENCE;
    while callback_panics() == before && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        callback_panics() > before,
        "the trampoline must count the panic instead of letting it unwind"
    );

    // The session kept running afterwards: cancelling still produces events.
    client.cancel().expect("cancel");
    client.wait_for_worker(PATIENCE).expect("the worker stops");
    drop(client);
    assert_eq!(leaked_handles(), 0);
    let delivered = seen.lock().expect("record").len();
    assert!(
        delivered > 0,
        "events before and after the panic still reached the consumer"
    );
}

fn set_info_request(class: u32, buffer: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&class.to_le_bytes());
    body.extend_from_slice(&(buffer.len() as u32).to_le_bytes());
    body.extend_from_slice(&[0u8; 24]);
    body.extend_from_slice(buffer);
    body
}

#[test]
fn rdp_drive_blocks_root_deletion_and_filters_escaping_symlinks_from_listings() {
    let root = std::env::temp_dir().join(format!("shellune-rdpdr-sandbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = root.join("mapped");
    let outside = root.join("outside");
    std::fs::create_dir_all(&base).expect("mapped");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(base.join("safe.txt"), b"ok").expect("safe");
    std::fs::write(outside.join("secret.txt"), b"secret").expect("secret");
    link_folder(&outside, &base.join("escape_dir"));
    let _ = link_file(&outside.join("secret.txt"), &base.join("escape_file.txt"));
    let _ = link_file(&outside.join("nonexistent.txt"), &base.join("dangling.txt"));

    let base_text = base.to_str().expect("utf-8").to_owned();

    // 1. Opening mapped root with FILE_DELETE_ON_CLOSE or marking it via
    //    FileDispositionInformation must be refused and leave the root intact.
    assert_eq!(
        open_status(
            &base_text,
            "\\",
            FILE_OPEN,
            FILE_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE
        ),
        STATUS_ACCESS_DENIED
    );
    let open_root = create_request("\\", FILE_OPEN, FILE_DIRECTORY_FILE);
    let mark_delete = set_info_request(FILE_DISPOSITION_INFORMATION, &[1u8]);
    let mark_delete_empty = set_info_request(FILE_DISPOSITION_INFORMATION, &[]);
    let root_delete = drive(
        &base_text,
        &[
            create(&open_root),
            DriveRequest {
                major: IRP_MJ_SET_INFORMATION,
                minor: 0,
                on_file: true,
                body: &mark_delete,
            },
            DriveRequest {
                major: IRP_MJ_SET_INFORMATION,
                minor: 0,
                on_file: true,
                body: &mark_delete_empty,
            },
            DriveRequest {
                major: IRP_MJ_CLOSE,
                minor: 0,
                on_file: true,
                body: &[],
            },
        ],
    );
    assert_eq!(
        root_delete,
        [
            STATUS_SUCCESS,
            STATUS_ACCESS_DENIED,
            STATUS_ACCESS_DENIED,
            STATUS_SUCCESS
        ]
    );
    assert!(base.exists() && base.join("safe.txt").exists());

    // 2. Directory listing filters out escaping symlinks/junctions and dangling symlinks.
    let list_req = query_directory_page("\\*", true);
    let replies = drive_replies(&base_text, &[create(&open_root), query(&list_req)]);
    assert_eq!(replies[0].0, STATUS_SUCCESS);
    assert_eq!(replies[1].0, STATUS_SUCCESS);
    let names = entry_names(&replies[1].1);
    assert!(names.contains(&"safe.txt".to_owned()), "{names:?}");
    assert!(!names.contains(&"escape_dir".to_owned()), "{names:?}");
    assert!(!names.contains(&"escape_file.txt".to_owned()), "{names:?}");
    assert!(!names.contains(&"dangling.txt".to_owned()), "{names:?}");

    // 3. Creating through a dangling symlink pointing outside the root is refused.
    if base.join("dangling.txt").symlink_metadata().is_ok() {
        assert_eq!(
            open_status(&base_text, "\\dangling.txt", FILE_OPEN_IF, 0),
            STATUS_ACCESS_DENIED
        );
        assert!(!outside.join("nonexistent.txt").exists());
    }

    unlink_folder(&base.join("escape_dir"));
    assert!(outside.join("secret.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

// -------------------------------------------------- RDP & VNC remote audio (R8)

#[test]
fn vnc_standard_server_without_qemu_audio_stays_connected_and_reports_unsupported() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind standard vnc peer");
    let port = listener.local_addr().expect("addr").port();
    let connections = Arc::new(AtomicUsize::new(0));
    let probe_disconnects = Arc::new(AtomicUsize::new(0));
    let fallback_saw_255 = Arc::new(AtomicBool::new(false));
    let fallback_encodings = Arc::new(Mutex::new(Vec::new()));
    let saw_key = Arc::new(AtomicBool::new(false));

    let connections_peer = Arc::clone(&connections);
    let probe_disconnects_peer = Arc::clone(&probe_disconnects);
    let fallback_saw_255_peer = Arc::clone(&fallback_saw_255);
    let fallback_enc_peer = Arc::clone(&fallback_encodings);
    let saw_key_peer = Arc::clone(&saw_key);

    thread::spawn(move || {
        for conn_index in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            connections_peer.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_nodelay(true);
            if start_vnc_session(&mut stream, 2, 2).is_err() {
                return;
            }
            let mut frame_sent = false;
            loop {
                let mut kind = [0u8; 1];
                if stream.read_exact(&mut kind).is_err() {
                    break;
                }
                if kind[0] == 255 {
                    // Like real TigerVNC/RealVNC/x11vnc, a standard server
                    // disconnects on unknown message 255.
                    if conn_index == 0 {
                        probe_disconnects_peer.fetch_add(1, Ordering::SeqCst);
                    } else {
                        fallback_saw_255_peer.store(true, Ordering::SeqCst);
                    }
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
                let Some(msg) = read_message(&mut stream, kind[0]) else {
                    break;
                };
                match msg {
                    ClientMessage::Encodings(list) if conn_index > 0 => {
                        *fallback_enc_peer.lock().unwrap() = list;
                    }
                    ClientMessage::UpdateRequest { .. } if !frame_sent => {
                        frame_sent = true;
                        let mut update = vec![0u8, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2];
                        update.extend_from_slice(&0i32.to_be_bytes());
                        for _ in 0..4 {
                            update.extend_from_slice(&[5, 6, 7, 0]);
                        }
                        if stream.write_all(&update).is_err() {
                            break;
                        }
                    }
                    ClientMessage::Key { .. } => {
                        saw_key_peer.store(true, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
    });

    let (factory, _sink_state) = MemoryAudioSinkFactory::new();
    let mut client = DesktopClient::new(Protocol::Vnc).expect("vnc client");
    client.set_server("127.0.0.1", port).expect("server");
    client.set_audio(true).expect("enable audio");
    client
        .set_audio_sink_factory(Arc::new(factory))
        .expect("inject sink");
    client.connect().expect("connect");

    let mut saw_frame = false;
    let mut saw_unsupported = false;
    let events = pump(&client, PATIENCE, |e| {
        if matches!(
            e,
            Event::Frame {
                width: 2,
                height: 2,
                ..
            }
        ) {
            saw_frame = true;
        }
        if matches!(e, Event::AudioState(AudioState::UnsupportedByServer)) {
            saw_unsupported = true;
        }
        saw_frame && saw_unsupported
    });
    assert!(states(&events).contains(&State::Connected), "{events:?}");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::State {
                state: State::Failed(_) | State::Closed,
                ..
            }
        )),
        "single-shot fallback must not publish Failed or Closed: {events:?}"
    );
    assert!(
        saw_frame,
        "video frame must arrive normally on non-audio VNC server: {events:?}"
    );
    assert!(
        saw_unsupported,
        "must report UnsupportedByServer: {events:?}"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "must perform exactly one clean fallback reconnect"
    );
    assert_eq!(
        probe_disconnects.load(Ordering::SeqCst),
        1,
        "only the initial optimistic probe should trigger a server close on 255"
    );
    assert!(
        !fallback_saw_255.load(Ordering::SeqCst),
        "fallback connection must never send RFB message 255"
    );
    assert!(
        !fallback_encodings.lock().unwrap().contains(&-259),
        "fallback connection must not advertise -259"
    );

    // Input keeps working on the live fallback session.
    client.key(0, 0x61, true, false).expect("key down");
    client.key(0, 0x61, false, false).expect("key up");
    let deadline = Instant::now() + PATIENCE;
    while !saw_key.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "keyboard input did not arrive");
        thread::sleep(Duration::from_millis(10));
    }

    client.cancel().expect("cancel");
    client.wait_for_worker(PATIENCE).expect("worker exits");
    assert_eq!(leaked_handles(), 0);
}

#[test]
fn a_silent_peer_can_be_cancelled_before_a_session_exists() {
    if !backends_built() {
        return;
    }
    for protocol in [Protocol::Vnc, Protocol::Rdp] {
        let peer = Scripted::start(Script::Silent);
        let mut client = DesktopClient::new(protocol).expect("client");
        client.set_server("127.0.0.1", peer.port).expect("server");
        client.connect().expect("connect starts");
        let deadline = Instant::now() + PATIENCE;
        while !peer.accepted.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        client.cancel().expect("cancel");
        let started = Instant::now();
        client
            .wait_for_worker(PATIENCE)
            .unwrap_or_else(|error| panic!("{protocol:?}: the worker stops: {error}"));
        assert!(
            started.elapsed() < PATIENCE,
            "{protocol:?} waited for the timeout"
        );
        let events = pump(&client, PATIENCE, |event| {
            matches!(
                event,
                Event::State {
                    state: State::Closed,
                    ..
                }
            )
        });
        never_connected(&events);
        assert_eq!(
            states(&events).last(),
            Some(&State::Closed),
            "{protocol:?}: {events:?}"
        );
        drop(client);
        assert_eq!(leaked_handles(), 0, "{protocol:?}");
    }
}
