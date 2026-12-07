//! ZMODEM framing: headers (hex, 16-bit binary, 32-bit binary), ZDLE escaping and data
//! subpackets, encoded and parsed incrementally.

use crate::ZDLE;
use crate::crc::{crc16, crc16_update};

pub const ZPAD: u8 = b'*';
pub const ZBIN: u8 = b'A';
pub const ZHEX: u8 = b'B';
pub const ZBIN32: u8 = b'C';

/// Ends a subpacket: the frame ends and a header follows.
pub const ZCRCE: u8 = b'h';
/// Ends a subpacket: the frame continues without an acknowledgement.
pub const ZCRCG: u8 = b'i';
/// Ends a subpacket: the frame continues and the receiver acknowledges (`ZACK`).
pub const ZCRCQ: u8 = b'j';
/// Ends a subpacket: the frame ends and the receiver acknowledges (`ZACK`).
pub const ZCRCW: u8 = b'k';
const ZRUB0: u8 = b'l';
const ZRUB1: u8 = b'm';

const XON: u8 = 0x11;
const XOFF: u8 = 0x13;

/// The largest data subpacket accepted. Senders use 1024; lrzsz accepts up to 8192.
pub const MAX_SUBPACKET: usize = 8192;

/// Frame types.
pub mod kind {
    pub const ZRQINIT: u8 = 0;
    pub const ZRINIT: u8 = 1;
    pub const ZSINIT: u8 = 2;
    pub const ZACK: u8 = 3;
    pub const ZFILE: u8 = 4;
    pub const ZSKIP: u8 = 5;
    pub const ZNAK: u8 = 6;
    pub const ZABORT: u8 = 7;
    pub const ZFIN: u8 = 8;
    pub const ZRPOS: u8 = 9;
    pub const ZDATA: u8 = 10;
    pub const ZEOF: u8 = 11;
    pub const ZFERR: u8 = 12;
    pub const ZCRC: u8 = 13;
    pub const ZCOMMAND: u8 = 18;
    pub const ZCAN: u8 = 16;
    pub const ZFREECNT: u8 = 17;
}

/// `ZRINIT` capability flags (ZF0).
pub mod caps {
    pub const CANFDX: u8 = 0x01;
    pub const CANOVIO: u8 = 0x02;
    pub const CANFC32: u8 = 0x20;
    pub const ESCCTL: u8 = 0x40;
}

/// `ZFILE` conversion option (ZF0): binary transfer.
pub const ZCBIN: u8 = 1;

/// How a header is encoded; binary headers also decide the data subpackets' check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Hex,
    Bin16,
    Bin32,
}

impl Format {
    pub fn crc32(self) -> bool {
        self == Self::Bin32
    }
}

/// A frame type and its four header bytes (ZP0..ZP3; flags are ZF3..ZF0 in the same
/// positions, so ZF0 is the last byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    pub data: [u8; 4],
}

impl Header {
    pub fn new(kind: u8) -> Self {
        Self { kind, data: [0; 4] }
    }

    pub fn with_position(kind: u8, position: u64) -> Self {
        // ZMODEM positions are 32-bit; larger files wrap like every other implementation.
        Self {
            kind,
            data: (position as u32).to_le_bytes(),
        }
    }

    pub fn with_flags(kind: u8, zf0: u8) -> Self {
        Self {
            kind,
            data: [0, 0, 0, zf0],
        }
    }

    pub fn position(&self) -> u64 {
        u64::from(u32::from_le_bytes(self.data))
    }

    pub fn zf0(&self) -> u8 {
        self.data[3]
    }

    fn bytes(&self) -> [u8; 5] {
        let [a, b, c, d] = self.data;
        [self.kind, a, b, c, d]
    }
}

/// Encodes a hex header: `**`, ZDLE, `B`, hex type, data and CRC-16, CR LF and — except
/// after ZACK and ZFIN — XON.
pub fn hex_header(header: Header) -> Vec<u8> {
    let bytes = header.bytes();
    let crc = crc16(&bytes);
    let mut out = Vec::with_capacity(22);
    out.extend_from_slice(crate::ZMODEM_HEX_PREFIX);
    for byte in bytes.into_iter().chain(crc.to_be_bytes()) {
        out.extend_from_slice(format!("{byte:02x}").as_bytes());
    }
    out.extend_from_slice(b"\r\x8a");
    if header.kind != kind::ZACK && header.kind != kind::ZFIN {
        out.push(XON);
    }
    out
}

/// Escapes bytes for the wire.
#[derive(Clone, Copy, Debug, Default)]
pub struct Escaper {
    /// Escape every control character, as a receiver asking `ESCCTL` wants.
    pub control: bool,
    last: u8,
}

impl Escaper {
    pub fn new(control: bool) -> Self {
        Self { control, last: 0 }
    }

    pub fn push(&mut self, out: &mut Vec<u8>, byte: u8) {
        let escape = match byte {
            ZDLE | 0x10 | 0x90 | XON | 0x91 | XOFF | 0x93 => true,
            // `@` CR is the Telnet escape; lrzsz escapes the CR after it.
            0x0d | 0x8d => self.last & 0x7f == b'@' || self.control,
            _ => self.control && byte & 0x60 == 0,
        };
        if escape {
            out.push(ZDLE);
            out.push(byte ^ 0x40);
            self.last = byte ^ 0x40;
        } else {
            out.push(byte);
            self.last = byte;
        }
    }

    pub fn extend(&mut self, out: &mut Vec<u8>, bytes: &[u8]) {
        for &byte in bytes {
            self.push(out, byte);
        }
    }
}

/// Encodes a binary header in `format` (`Bin16` or `Bin32`).
pub fn bin_header(header: Header, format: Format, escaper: &mut Escaper) -> Vec<u8> {
    let bytes = header.bytes();
    let mut out = Vec::with_capacity(16);
    out.push(ZPAD);
    out.push(ZDLE);
    if format.crc32() {
        out.push(ZBIN32);
        escaper.extend(&mut out, &bytes);
        escaper.extend(&mut out, &crc32fast::hash(&bytes).to_le_bytes());
    } else {
        out.push(ZBIN);
        escaper.extend(&mut out, &bytes);
        escaper.extend(&mut out, &crc16(&bytes).to_be_bytes());
    }
    out
}

/// Appends a data subpacket ending in `end` (`ZCRCE`, `ZCRCG`, `ZCRCQ` or `ZCRCW`).
pub fn subpacket(out: &mut Vec<u8>, data: &[u8], end: u8, crc32: bool, escaper: &mut Escaper) {
    escaper.extend(out, data);
    out.push(ZDLE);
    out.push(end);
    if crc32 {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(data);
        hasher.update(&[end]);
        escaper.extend(out, &hasher.finalize().to_le_bytes());
    } else {
        let crc = crc16_update(crc16(data), &[end]);
        escaper.extend(out, &crc.to_be_bytes());
    }
    if end == ZCRCW {
        out.push(XON);
    }
}

/// The result of parsing from the start of a buffer.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed<T> {
    /// More bytes are needed; nothing was consumed.
    Incomplete,
    /// A value and the bytes it used.
    Done(T, usize),
    /// The bytes are damaged; skip this many and resynchronise.
    Bad(usize),
    /// Five CANs in a row: the remote end aborted.
    Cancelled,
}

enum Escaped {
    Byte(u8),
    End(u8),
}

/// Whether `bytes` holds five CANs in a row — the remote end's abort.
pub fn has_cancel(bytes: &[u8]) -> bool {
    bytes
        .windows(5)
        .any(|window| window.iter().all(|&b| b == ZDLE))
}

/// Reads one escaped byte at `*at`. `Ok(None)` means more bytes are needed.
fn read_escaped(buf: &[u8], at: &mut usize) -> Result<Option<Escaped>, Parsed<()>> {
    loop {
        let Some(&byte) = buf.get(*at) else {
            return Ok(None);
        };
        match byte {
            // Flow control characters on the line are noise; real ones are escaped.
            XON | XOFF | 0x91 | 0x93 => *at += 1,
            ZDLE => {
                let mut next = *at + 1;
                while matches!(buf.get(next), Some(&(XON | XOFF | 0x91 | 0x93))) {
                    next += 1;
                }
                let Some(&escaped) = buf.get(next) else {
                    return Ok(None);
                };
                if escaped == ZDLE {
                    let run = buf[*at..].iter().take_while(|&&b| b == ZDLE).count();
                    if run >= 5 {
                        return Err(Parsed::Cancelled);
                    }
                    if *at + run == buf.len() {
                        return Ok(None);
                    }
                    return Err(Parsed::Bad(*at + 1));
                }
                *at = next + 1;
                return match escaped {
                    ZCRCE | ZCRCG | ZCRCQ | ZCRCW => Ok(Some(Escaped::End(escaped))),
                    ZRUB0 => Ok(Some(Escaped::Byte(0x7f))),
                    ZRUB1 => Ok(Some(Escaped::Byte(0xff))),
                    _ if escaped & 0x60 == 0x40 => Ok(Some(Escaped::Byte(escaped ^ 0x40))),
                    _ => Err(Parsed::Bad(*at)),
                };
            }
            _ => {
                *at += 1;
                return Ok(Some(Escaped::Byte(byte)));
            }
        }
    }
}

fn read_bytes<const N: usize>(buf: &[u8], at: &mut usize) -> Result<Option<[u8; N]>, Parsed<()>> {
    let mut out = [0u8; N];
    for slot in &mut out {
        match read_escaped(buf, at)? {
            None => return Ok(None),
            Some(Escaped::Byte(byte)) => *slot = byte,
            Some(Escaped::End(_)) => return Err(Parsed::Bad(*at)),
        }
    }
    Ok(Some(out))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parses the 14 hex digits after `**` ZDLE `B` (type, four bytes, CRC-16).
/// `Done` counts only the digits.
pub fn parse_hex_digits(buf: &[u8]) -> Parsed<Header> {
    let mut bytes = [0u8; 7];
    for (index, slot) in bytes.iter_mut().enumerate() {
        let (Some(&high), Some(&low)) = (buf.get(index * 2), buf.get(index * 2 + 1)) else {
            // A digit that is already wrong makes the header bad without waiting.
            let present = &buf[index * 2..];
            return if present.iter().all(|&b| hex_value(b).is_some()) {
                Parsed::Incomplete
            } else {
                Parsed::Bad(1)
            };
        };
        match (hex_value(high), hex_value(low)) {
            (Some(high), Some(low)) => *slot = high << 4 | low,
            _ => return Parsed::Bad(1),
        }
    }
    let crc = u16::from_be_bytes([bytes[5], bytes[6]]);
    if crc16(&bytes[..5]) != crc {
        return Parsed::Bad(1);
    }
    Parsed::Done(
        Header {
            kind: bytes[0],
            data: [bytes[1], bytes[2], bytes[3], bytes[4]],
        },
        14,
    )
}

/// Finds the next header in `buf`, skipping noise before it.
#[derive(Debug, PartialEq, Eq)]
pub enum HeaderScan {
    /// No complete header yet; the first `noise` bytes can be dropped.
    Incomplete {
        noise: usize,
    },
    Found {
        header: Header,
        format: Format,
        consumed: usize,
    },
    Cancelled,
}

pub fn scan_header(buf: &[u8]) -> HeaderScan {
    if has_cancel(buf) {
        return HeaderScan::Cancelled;
    }
    let mut from = 0;
    loop {
        let Some(start) = buf[from..]
            .iter()
            .position(|&b| b == ZPAD)
            .map(|p| p + from)
        else {
            // Keep a trailing run of CANs: it may grow into an abort.
            let cans = buf.iter().rev().take_while(|&&b| b == ZDLE).count();
            return HeaderScan::Incomplete {
                noise: buf.len() - cans,
            };
        };
        let mut at = start;
        while buf.get(at) == Some(&ZPAD) {
            at += 1;
        }
        let incomplete = HeaderScan::Incomplete { noise: start };
        match buf.get(at) {
            None => return incomplete,
            Some(&ZDLE) => {}
            Some(_) => {
                from = at;
                continue;
            }
        }
        let Some(&format) = buf.get(at + 1) else {
            return incomplete;
        };
        let body = at + 2;
        let parsed = match format {
            ZHEX => match parse_hex_digits(&buf[body..]) {
                Parsed::Done(header, used) => {
                    let mut end = body + used;
                    // CR, LF (often with the high bit set) and XON close a hex header.
                    while matches!(buf.get(end), Some(&(b'\r' | 0x8d | b'\n' | 0x8a | XON))) {
                        end += 1;
                    }
                    Parsed::Done((header, Format::Hex), end)
                }
                Parsed::Incomplete => Parsed::Incomplete,
                _ => Parsed::Bad(body),
            },
            ZBIN | ZBIN32 => parse_bin(buf, body, format == ZBIN32),
            _ => Parsed::Bad(at + 1),
        };
        match parsed {
            Parsed::Done((header, format), consumed) => {
                return HeaderScan::Found {
                    header,
                    format,
                    consumed,
                };
            }
            Parsed::Incomplete => return incomplete,
            Parsed::Cancelled => return HeaderScan::Cancelled,
            Parsed::Bad(next) => from = next.max(at + 1),
        }
    }
}

fn parse_bin(buf: &[u8], body: usize, crc32: bool) -> Parsed<(Header, Format)> {
    let mut at = body;
    let result = (|| {
        let Some(bytes) = read_bytes::<5>(buf, &mut at)? else {
            return Ok(None);
        };
        let ok = if crc32 {
            let Some(crc) = read_bytes::<4>(buf, &mut at)? else {
                return Ok(None);
            };
            crc32fast::hash(&bytes) == u32::from_le_bytes(crc)
        } else {
            let Some(crc) = read_bytes::<2>(buf, &mut at)? else {
                return Ok(None);
            };
            crc16(&bytes) == u16::from_be_bytes(crc)
        };
        Ok(Some((bytes, ok)))
    })();
    match result {
        Ok(None) => Parsed::Incomplete,
        Ok(Some((_, false))) => Parsed::Bad(body),
        Ok(Some((bytes, true))) => Parsed::Done(
            (
                Header {
                    kind: bytes[0],
                    data: [bytes[1], bytes[2], bytes[3], bytes[4]],
                },
                if crc32 { Format::Bin32 } else { Format::Bin16 },
            ),
            at,
        ),
        Err(Parsed::Cancelled) => Parsed::Cancelled,
        Err(_) => Parsed::Bad(body),
    }
}

/// A data subpacket's payload and how it ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Subpacket {
    pub data: Vec<u8>,
    pub end: u8,
}

/// Parses one data subpacket from the start of `buf`.
pub fn parse_subpacket(buf: &[u8], crc32: bool) -> Parsed<Subpacket> {
    let mut at = 0;
    let mut data = Vec::new();
    let end = loop {
        match read_escaped(buf, &mut at) {
            Ok(None) => return Parsed::Incomplete,
            Ok(Some(Escaped::Byte(byte))) => {
                data.push(byte);
                if data.len() > MAX_SUBPACKET {
                    return Parsed::Bad(at);
                }
            }
            Ok(Some(Escaped::End(end))) => break end,
            Err(Parsed::Cancelled) => return Parsed::Cancelled,
            Err(_) => return Parsed::Bad(at.max(1)),
        }
    };
    let ok = if crc32 {
        match read_bytes::<4>(buf, &mut at) {
            Ok(None) => return Parsed::Incomplete,
            Ok(Some(crc)) => {
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(&data);
                hasher.update(&[end]);
                hasher.finalize() == u32::from_le_bytes(crc)
            }
            Err(Parsed::Cancelled) => return Parsed::Cancelled,
            Err(_) => false,
        }
    } else {
        match read_bytes::<2>(buf, &mut at) {
            Ok(None) => return Parsed::Incomplete,
            Ok(Some(crc)) => crc16_update(crc16(&data), &[end]) == u16::from_be_bytes(crc),
            Err(Parsed::Cancelled) => return Parsed::Cancelled,
            Err(_) => false,
        }
    };
    if !ok {
        return Parsed::Bad(at.max(1));
    }
    // XON after ZCRCW is flow control, not data.
    while matches!(buf.get(at), Some(&XON)) {
        at += 1;
    }
    Parsed::Done(Subpacket { data, end }, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_headers_match_what_lrzsz_writes() {
        assert_eq!(
            hex_header(Header::new(kind::ZRQINIT)),
            b"**\x18B00000000000000\r\x8a\x11"
        );
        let zrinit = Header::with_flags(kind::ZRINIT, caps::CANFDX | caps::CANOVIO | caps::CANFC32);
        assert_eq!(hex_header(zrinit), b"**\x18B0100000023be50\r\x8a\x11");
        assert_eq!(
            hex_header(Header::new(kind::ZFIN)),
            b"**\x18B0800000000022d\r\x8a"
        );
    }

    #[test]
    fn every_header_format_round_trips() {
        let header = Header::with_position(kind::ZDATA, 0x0102_1811);
        for format in [Format::Bin16, Format::Bin32] {
            let bytes = bin_header(header, format, &mut Escaper::default());
            assert_eq!(
                scan_header(&bytes),
                HeaderScan::Found {
                    header,
                    format,
                    consumed: bytes.len()
                }
            );
        }
        let bytes = hex_header(header);
        let mut noisy = b"rz waiting to receive.".to_vec();
        noisy.extend_from_slice(&bytes);
        assert_eq!(
            scan_header(&noisy),
            HeaderScan::Found {
                header,
                format: Format::Hex,
                consumed: noisy.len()
            }
        );
        assert_eq!(header.position(), 0x0102_1811);
    }

    #[test]
    fn a_damaged_or_partial_header_is_not_accepted() {
        let mut bytes = hex_header(Header::new(kind::ZRINIT));
        bytes[6] = b'1';
        assert!(matches!(scan_header(&bytes), HeaderScan::Incomplete { .. }));
        let bytes = bin_header(
            Header::new(kind::ZFILE),
            Format::Bin32,
            &mut Escaper::default(),
        );
        assert_eq!(
            scan_header(&bytes[..bytes.len() - 1]),
            HeaderScan::Incomplete { noise: 0 }
        );
        assert_eq!(
            scan_header(b"abc\x18\x18\x18\x18\x18"),
            HeaderScan::Cancelled
        );
    }

    #[test]
    fn escaping_covers_the_control_bytes_a_line_eats() {
        let all: Vec<u8> = (0..=255).collect();
        let mut out = Vec::new();
        Escaper::new(false).extend(&mut out, &all);
        for byte in [ZDLE, 0x10, 0x11, 0x13, 0x90, 0x91, 0x93] {
            assert!(
                !out.windows(1).any(|w| w[0] == byte && byte != ZDLE),
                "{byte:#x} must not appear raw"
            );
        }
        let mut controls = Vec::new();
        Escaper::new(true).extend(&mut controls, &all);
        assert!(controls.iter().all(|&b| b == ZDLE || b & 0x60 != 0));
    }

    #[test]
    fn subpackets_round_trip_with_either_check() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1024).collect();
        for crc32 in [false, true] {
            for end in [ZCRCE, ZCRCG, ZCRCQ, ZCRCW] {
                let mut out = Vec::new();
                subpacket(&mut out, &data, end, crc32, &mut Escaper::default());
                let Parsed::Done(parsed, used) = parse_subpacket(&out, crc32) else {
                    panic!("subpacket did not parse");
                };
                assert_eq!(
                    parsed,
                    Subpacket {
                        data: data.clone(),
                        end
                    }
                );
                assert_eq!(used, out.len());
                assert_eq!(
                    parse_subpacket(&out[..out.len() / 2], crc32),
                    Parsed::Incomplete
                );
                let mut damaged = out.clone();
                damaged[10] ^= 0x01;
                assert!(matches!(parse_subpacket(&damaged, crc32), Parsed::Bad(_)));
            }
        }
    }
}
