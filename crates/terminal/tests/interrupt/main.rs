//! Ctrl+C into real terminals, in a process of its own.
//!
//! This machine stops delivering the byte once a process has created and closed many
//! terminals (see `../support/session.rs`), so nothing else belongs in this program. The
//! flood it starts is `shellune-flood`, which only the `test-support` feature builds.

mod local_interrupt;
mod multi_session;
#[path = "../support/session.rs"]
mod session;
mod support;
