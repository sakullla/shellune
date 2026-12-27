//! Real shells, their integration scripts and the compact scrollback.
//!
//! The interrupt tests are a program of their own (`tests/interrupt`): a process that
//! already opened many terminals can stop delivering Ctrl+C.

mod compact_scrollback;
mod local_shell;
#[path = "../support/session.rs"]
mod session;
mod shell_integration;
