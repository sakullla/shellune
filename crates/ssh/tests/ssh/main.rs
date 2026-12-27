//! The SSH crate through its public API: batch runs, jump hosts, forwarding and file
//! transfers.
//!
//! The tests that need a real `sshd` print `NOT RUN` when this host cannot start one, and
//! still count as passed. Forwarded traffic and a whole SCP copy have no in-process
//! counterpart, so such a run says nothing about them.

mod batch;
#[path = "../support/fixture.rs"]
mod fixture;
mod forwarding;
mod jump;
mod openssh;
mod scp_transfer;
mod sftp_transfer;
