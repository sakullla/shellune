//! Device-local MCP Server settings (`mcp.json`, R1, R7, R11).
//!
//! Local MCP Server enablement and loopback port are strictly device-local and
//! excluded from portable backups and WebDAV sync. The Bearer Token itself is
//! never written here; it lives exclusively in [`crate::SecretStore`] under
//! [`crate::AppSecret::McpToken`].
//!
//! By default (`McpSettings::default()`), `enabled` is `false` and `port` is
//! `0` (meaning auto-select a free loopback port on `127.0.0.1` once the user
//! explicitly turns the server on).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the device-local MCP settings file inside the data directory.
pub const FILE_NAME: &str = "mcp.json";

/// Format version written for `mcp.json`.
pub const MCP_SETTINGS_FORMAT_VERSION: u32 = 1;

const LABEL: &str = "MCP settings";

const fn default_version() -> u32 {
    MCP_SETTINGS_FORMAT_VERSION
}

/// Device-local configuration for the loopback MCP Server (R1, R7, R11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSettings {
    #[serde(default = "default_version")]
    version: u32,
    /// Whether the local MCP Server is enabled. Defaults to `false` (R1, R7).
    #[serde(default)]
    pub enabled: bool,
    /// Loopback TCP port on `127.0.0.1`. `0` selects an ephemeral free port.
    #[serde(default)]
    pub port: u16,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            version: MCP_SETTINGS_FORMAT_VERSION,
            enabled: false,
            port: 0,
        }
    }
}

impl McpSettings {
    /// Creates settings with the given enabled flag and loopback port (`0` for ephemeral).
    #[must_use]
    pub const fn new(enabled: bool, port: u16) -> Self {
        Self {
            version: MCP_SETTINGS_FORMAT_VERSION,
            enabled,
            port,
        }
    }

    /// Format version.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Validates the loaded settings document.
    ///
    /// # Errors
    ///
    /// Returns a reason string if the format version is unsupported.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != MCP_SETTINGS_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported ({MCP_SETTINGS_FORMAT_VERSION})",
                self.version
            ));
        }
        Ok(())
    }
}

/// Device-local store for `mcp.json`.
#[derive(Clone, Debug)]
pub struct McpSettingsStore {
    root: PathBuf,
}

impl McpSettingsStore {
    /// A store inside `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `mcp.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Loads `mcp.json` strictly. A missing file returns defaults
    /// (`enabled: false`, `port: 0`).
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, or `SECRET_KEYS`
    /// rejection without altering the file on disk.
    pub fn load(&self) -> Result<McpSettings, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            MCP_SETTINGS_FORMAT_VERSION,
            LABEL,
            McpSettings::validate,
        )
    }

    /// Loads `mcp.json`, falling back safely to defaults (`enabled: false`)
    /// while returning any error for UI reporting.
    #[must_use]
    pub fn load_reported(&self) -> (McpSettings, Option<PersistError>) {
        match self.load() {
            Ok(settings) => (settings, None),
            Err(error) => (McpSettings::default(), Some(error)),
        }
    }

    /// Writes `mcp.json` atomically under [`crate::StorageLock`] with `0o600`
    /// permissions on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on encode or write failure.
    pub fn save(&self, settings: &McpSettings) -> Result<(), PersistError> {
        settings.validate().map_err(|reason| PersistError::Encode {
            label: LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(settings).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("shellune-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn defaults_to_disabled_and_round_trips_atomically() {
        let dir = scratch("round-trip");
        let store = McpSettingsStore::at(&dir);
        let missing = store.load().expect("missing gives default");
        assert!(!missing.enabled, "MCP server must default to off");
        assert_eq!(missing.port, 0);

        let settings = McpSettings {
            enabled: true,
            port: 39_123,
            ..McpSettings::default()
        };
        store.save(&settings).expect("saves");
        assert_eq!(store.load().expect("loads"), settings);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_token_field_corrupt_json_and_newer_version_while_defaulting_off() {
        let dir = scratch("errors");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = McpSettingsStore::at(&dir);

        // Plaintext token field must be refused without echoing the token.
        std::fs::write(
            store.path(),
            br#"{"version":1,"enabled":true,"port":39000,"token":"mcp-secret-xyz"}"#,
        )
        .expect("write");
        let (fallback, err) = store.load_reported();
        assert!(
            !fallback.enabled,
            "corrupt/rejected file never auto-enables MCP"
        );
        let msg = err.expect("error reported").to_string();
        assert!(msg.contains("token"), "{msg}");
        assert!(!msg.contains("mcp-secret-xyz"), "{msg}");

        // Higher version refused
        std::fs::write(store.path(), br#"{"version":5,"enabled":true,"port":0}"#).expect("write");
        assert!(matches!(
            store.load(),
            Err(PersistError::UnsupportedVersion { found: 5, .. })
        ));

        let _ = std::fs::remove_dir_all(dir);
    }
}
