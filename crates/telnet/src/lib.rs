//! Telnet for Shellune (R6).
//!
//! This crate owns the Telnet protocol: escaping the `IAC` byte, negotiating the
//! options a terminal needs (BINARY, SGA, ECHO, NAWS and TTYPE) and a session that runs
//! over any byte stream the SSH crate can open - a direct TCP connection, a proxied one
//! or a forwarded channel of an SSH jump chain - so a Telnet endpoint is reached exactly
//! the way an SSH host is.
//!
//! Telnet carries everything in clear text. Nothing in this crate stores or logs what
//! is typed; the window warns before a first connection and marks an unencrypted
//! session as such.
//!
//! The protocol and session layers are added on top of the constants below.

/// The command bytes of RFC 854 this crate interprets.
pub mod command {
    /// "Interpret as command": every command starts with it, and a data byte of this
    /// value is sent twice.
    pub const IAC: u8 = 255;
    /// Refuses to perform an option.
    pub const DONT: u8 = 254;
    /// Asks the other side to perform an option.
    pub const DO: u8 = 253;
    /// Refuses to perform an option on this side.
    pub const WONT: u8 = 252;
    /// Offers to perform an option on this side.
    pub const WILL: u8 = 251;
    /// Starts a subnegotiation.
    pub const SB: u8 = 250;
    /// Ends a subnegotiation.
    pub const SE: u8 = 240;
}

/// The option codes this crate negotiates.
pub mod option {
    /// RFC 856: 8-bit data in both directions.
    pub const BINARY: u8 = 0;
    /// RFC 857: the remote end echoes what is typed.
    pub const ECHO: u8 = 1;
    /// RFC 858: no go-ahead signals; a full-duplex terminal.
    pub const SUPPRESS_GO_AHEAD: u8 = 3;
    /// RFC 1091: the terminal type is reported on request.
    pub const TERMINAL_TYPE: u8 = 24;
    /// RFC 1073: the window size is reported and updated.
    pub const NAWS: u8 = 31;
}

/// The terminal type reported to the remote end, the same the local PTY announces.
pub const TERMINAL_TYPE: &str = "xterm-256color";

/// The port a Telnet endpoint listens on unless it says otherwise.
pub const DEFAULT_PORT: u16 = shellune_core::DEFAULT_TELNET_PORT;
