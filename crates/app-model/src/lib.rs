//! The application logic of Shellune that draws nothing.
//!
//! These modules hold state, rules and wording between the domain crates below and the
//! window above. Nothing here depends on GPUI, so changing one of them and running its
//! tests never builds the window. The application re-exports every module from its `app`
//! module.

/// Login scripts and triggers inside one terminal pane (R3).
pub mod automation;
pub mod copy;
pub mod files;
pub mod forwarding;
pub mod glyphs;
pub mod hosts;
/// ZMODEM and trzsz transfers inside one terminal pane (R8).
pub mod inband;
pub mod layout;
pub mod monogram;
pub mod nav;
/// Desktop notifications for terminals in the background (R2).
pub mod notify;
pub mod os_icons;
/// Clickable file paths in terminal output (R6).
pub mod path_open;
pub mod product;
/// The loopback bridge that carries a remote desktop through its proxy (R5).
pub mod proxy_bridge;
pub mod remote;
/// The local shell profiles configured in Settings (R6).
pub mod shells;
/// Telnet sessions a saved Telnet record opens, directly or through SSH jumps (R6).
pub mod telnet;
pub mod transfers;
/// Self-update: the stages of an update, its failures in words, and the seam the window
/// calls the updater through (R2, R3).
pub mod update;
