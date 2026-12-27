//! The SSH crate through its public API: batch runs, jump hosts, forwarding and file
//! transfers.
//!
//! The tests that need a real `sshd` print `NOT RUN` when this host cannot start one; the
//! same behaviour is covered in process by the unit tests of the crate.

mod batch;
#[path = "../support/fixture.rs"]
mod fixture;
mod forwarding;
mod jump;
mod openssh;
mod scp_transfer;
mod sftp_transfer;
