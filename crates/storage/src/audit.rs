//! The closed set of keys the store writes, and the closed set of fields it logs.
//!
//! Two allowlists stand between a future change and a leaked secret:
//!
//! * `CONFIG_KEYS` lists every key the persisted document may contain. A test
//!   walks the serialized JSON and fails on any key outside it, so adding a
//!   password field has to be a deliberate edit to this list as well.
//! * `LOG_FIELDS` lists every field a `StoreEvent` line may contain, with the same
//!   test over the rendered lines. The store logs counts, paths and reasons —
//!   never the contents of a host record.
//!
//! Both lists are also checked for names that mean "secret", so the allowlist
//! itself cannot be the way a credential gets written.

use std::path::PathBuf;

/// Every key the persisted document may contain, in one flat list.
///
/// The list is flat rather than nested because the audit walks the whole document:
/// a key found at any depth must be one of these.
pub const CONFIG_KEYS: &[&str] = &[
    "version",
    "hosts",
    "recents",
    // The favourite marks: identifiers of saved records, nothing else.
    "favorites",
    "id",
    "name",
    "address",
    "port",
    "user",
    "group",
    // A path, never key material: an imported `IdentityFile` is remembered so the
    // next connection can offer it, and the key itself stays on disk where the
    // user put it.
    "identity_file",
    "host",
    "last_connected_unix",
    "connections",
    // Jump targets are host ids. The command is the ProxyCommand text, not a
    // secret and not something the store executes.
    "jumps",
    "proxy_command",
    // Forwarding rules: endpoints and the host that would carry the tunnel.
    "rules",
    "kind",
    "listen",
    "target",
    // Workspace snapshot: tabs, pane tree, panel arrangement, and v2 multi-window bounds.
    "windows",
    "bounds",
    "x",
    "y",
    "width",
    "height",
    "maximized",
    "tabs",
    "active_tab",
    "panel",
    "title",
    // Per-host SSH security profile and automatic reconnect policy (R2, R10).
    "security_profile",
    "auto_reconnect",
    "enabled",
    "max_attempts",
    "initial_delay_secs",
    "max_delay_secs",
    // A tab's own name and distinguishing colour: what the user called it, not a
    // secret. Both are optional, so a file written before they existed still loads.
    "custom_title",
    "accent",
    "root",
    "active_pane",
    "node",
    "pane",
    "axis",
    "ratio",
    "first",
    "second",
    "mode",
    "shell",
    "visible",
    "section",
    // Connections whose protocol is not SSH: each carries its own protocol tag and
    // only the fields its protocol has. None of these can hold a credential.
    //
    // The saved-secret flag is listed even though its name contains "secret": it is a
    // boolean saying the system store *may* hold a credential for the record, and the
    // key is what tells a reader of the file not to look for the value here. The
    // self-test below allows that one name and refuses every other.
    "remember_secret",
    "protocol",
    "domain",
    "certificate",
    "security",
    "device",
    "baud",
    "data_bits",
    "parity",
    "stop_bits",
    "flow",
    "local_echo",
    // Desktop connections: whether the clipboard is shared (written only when it is
    // turned off) and the local folder an RDP session maps as a drive. A folder
    // path, never file contents or a credential.
    "clipboard",
    "drive_folder",
];

/// Every field a log line may contain.
pub const LOG_FIELDS: &[&str] = &[
    "storage.loaded",
    "storage.saved",
    "storage.load_failed",
    "storage.save_failed",
    "path",
    "hosts",
    "connections",
    "groups",
    "recents",
    "reason",
];

/// One thing the store did, in the shape it is logged in.
///
/// A value rather than a formatted string so a caller can decide where it goes and
/// a test can inspect the fields without parsing free text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreEvent {
    /// A file was read, or did not exist yet.
    Loaded {
        /// The file that was read.
        path: PathBuf,
        /// How many hosts it contained.
        hosts: usize,
    },
    /// The records were written.
    Saved {
        /// The file that was written.
        path: PathBuf,
        /// How many SSH hosts were written.
        hosts: usize,
        /// How many saved connections of another protocol were written.
        ///
        /// Counted apart from the hosts because the two live in different lists in the
        /// document, and a support log that said "5 hosts" for three desktop
        /// connections and two servers would be untrue.
        connections: usize,
        /// How many distinct groups they use.
        groups: usize,
        /// How many recent connections were written.
        recents: usize,
    },
    /// The file could not be read or understood.
    LoadFailed {
        /// The file that failed.
        path: PathBuf,
        /// What the layer reported.
        reason: String,
    },
    /// The records could not be written.
    SaveFailed {
        /// The file that failed.
        path: PathBuf,
        /// What the operating system reported.
        reason: String,
    },
}

impl StoreEvent {
    /// The field names this event logs, in order.
    #[must_use]
    pub fn field_names(&self) -> &'static [&'static str] {
        match self {
            Self::Loaded { .. } => &["storage.loaded", "path", "hosts"],
            Self::Saved { .. } => &[
                "storage.saved",
                "path",
                "hosts",
                "connections",
                "groups",
                "recents",
            ],
            Self::LoadFailed { .. } => &["storage.load_failed", "path", "reason"],
            Self::SaveFailed { .. } => &["storage.save_failed", "path", "reason"],
        }
    }

    /// The event name, which is the first token of the line.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Loaded { .. } => "storage.loaded",
            Self::Saved { .. } => "storage.saved",
            Self::LoadFailed { .. } => "storage.load_failed",
            Self::SaveFailed { .. } => "storage.save_failed",
        }
    }

    /// The line to log.
    ///
    /// Values are quoted so a path with a space stays one field; nothing else is
    /// escaped, because nothing else is logged.
    #[must_use]
    pub fn line(&self) -> String {
        let mut line = self.name().to_owned();
        match self {
            Self::Loaded { path, hosts } => {
                line.push_str(&format!(" path=\"{}\" hosts={hosts}", path.display()));
            }
            Self::Saved {
                path,
                hosts,
                connections,
                groups,
                recents,
            } => {
                line.push_str(&format!(
                    " path=\"{}\" hosts={hosts} connections={connections} groups={groups} recents={recents}",
                    path.display()
                ));
            }
            Self::LoadFailed { path, reason } | Self::SaveFailed { path, reason } => {
                line.push_str(&format!(" path=\"{}\" reason=\"{reason}\"", path.display()));
            }
        }
        line
    }
}
