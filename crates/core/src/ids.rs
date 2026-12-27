//! Opaque identifiers for domain objects.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Creates a fresh random identifier.
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            /// Wraps an identifier that was persisted earlier.
            #[must_use]
            pub fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            /// Returns the underlying value, for storage keys and logging.
            #[must_use]
            pub fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, formatter)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{}({})", stringify!($name), self.0)
            }
        }
    };
}

define_id! {
    /// Identifies a stored SSH host configuration.
    HostId
}

define_id! {
    /// Identifies one terminal session, local or remote.
    SessionId
}

define_id! {
    /// Identifies one file transfer task.
    TransferId
}

define_id! {
    /// Identifies one saved port-forwarding rule.
    ForwardId
}

define_id! {
    /// Identifies one workspace tab.
    TabId
}

define_id! {
    /// Identifies one pane inside a workspace tab.
    PaneId
}

define_id! {
    /// Identifies a managed SSH key, independently of any device-local key path.
    KeyId
}

define_id! {
    /// Identifies a connection credential that may be shared by several hosts.
    CredentialId
}

define_id! {
    /// Identifies one saved Runbook note.
    NoteId
}

define_id! {
    /// Identifies one configured AI model provider.
    AiProviderId
}

define_id! {
    /// Identifies one configured external MCP server client.
    ExternalMcpServerId
}
