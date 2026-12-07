//! Files carried inside a terminal stream: ZMODEM and trzsz (R8).
//!
//! The crate is pure state machines. A pane hands every chunk of output to a detector;
//! once a complete handshake is seen, the bytes go to a session of the matching
//! protocol, which answers with the bytes to write back to the remote end and with the
//! events the window shows (a file to choose, progress, a finished file, a failure).
//! Nothing here opens a file, a socket or a window, so every protocol path is tested
//! without one.
//!
//! The protocol layers are added on top of the constants below.

/// ZMODEM's data link escape (`ZDLE`, the same byte as CAN).
pub const ZDLE: u8 = 0x18;

/// The prefix of every ZMODEM hex header: `**`, ZDLE, `B`.
pub const ZMODEM_HEX_PREFIX: &[u8] = b"**\x18B";

/// The prefix of a trzsz handshake line.
pub const TRZSZ_MAGIC_PREFIX: &[u8] = b"::TRZSZ:TRANSFER:";

/// How long a transfer may go without progress before it is abandoned, in seconds.
pub const NO_PROGRESS_TIMEOUT_SECS: u64 = 30;
