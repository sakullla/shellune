//! Device-local external MCP Client server definitions (`mcp_clients.json`, R7).
//!
//! External MCP server configurations (local `stdio` child processes and remote
//! or local `Streamable HTTP` endpoints) are strictly device-local and excluded
//! from portable backups and WebDAV sync.
//!
//! Secret values (environment variable values and HTTP authentication/custom
//! header values) NEVER live in this file — only their *key names* (`env_keys`
//! and `header_keys`) are recorded here, while the encrypted values are stored
//! in [`crate::VaultStore`] keyed by [`ExternalMcpServerId`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::tool_policy::ExternalMcpGrant;
use shellune_core::{ExternalMcpServerId, check_ai_base_url};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the device-local external MCP client configuration file.
pub const FILE_NAME: &str = "mcp_clients.json";

/// Format version written for `mcp_clients.json`.
pub const MCP_CLIENTS_FORMAT_VERSION: u32 = 1;

/// Maximum number of configured external MCP servers per device.
pub const MAX_EXTERNAL_MCP_SERVERS: usize = 64;

/// Maximum characters for an external MCP server display name.
pub const MAX_EXTERNAL_MCP_NAME_CHARS: usize = 64;

/// Maximum characters for a stdio executable command path or name.
pub const MAX_EXTERNAL_MCP_COMMAND_CHARS: usize = 512;

/// Maximum number of argv entries on one stdio external MCP server.
pub const MAX_EXTERNAL_MCP_ARGS: usize = 64;

/// Maximum characters for one argv entry.
pub const MAX_EXTERNAL_MCP_ARG_CHARS: usize = 1_024;

/// Maximum characters for a stdio working directory path.
pub const MAX_EXTERNAL_MCP_CWD_CHARS: usize = 1_024;

/// Maximum number of environment variable or HTTP header key names per server.
pub const MAX_EXTERNAL_MCP_KEYS_PER_SERVER: usize = 64;

/// Maximum characters for an environment variable or HTTP header key name.
pub const MAX_EXTERNAL_MCP_KEY_NAME_CHARS: usize = 128;

/// Maximum number of per-tool grant overrides per server.
pub const MAX_EXTERNAL_MCP_TOOL_OVERRIDES: usize = 256;

/// Maximum characters for an external MCP tool name.
pub const MAX_EXTERNAL_MCP_TOOL_NAME_CHARS: usize = 128;

/// Default request timeout in seconds for external MCP tool discovery and calls.
pub const DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS: u64 = 30;

/// Minimum allowed request timeout in seconds.
pub const MIN_EXTERNAL_MCP_TIMEOUT_SECS: u64 = 5;

/// Maximum allowed request timeout in seconds.
pub const MAX_EXTERNAL_MCP_TIMEOUT_SECS: u64 = 300;

const LABEL: &str = "external MCP clients";

const fn default_version() -> u32 {
    MCP_CLIENTS_FORMAT_VERSION
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Non-secret transport definition for one external MCP server (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExternalMcpTransport {
    /// Local child process speaking newline-delimited JSON-RPC over stdin/stdout.
    Stdio {
        /// Program path or command name executed directly (no shell interpolation).
        command: String,
        /// Optional command-line arguments passed via argv.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Optional working directory for the child process.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Environment variable key names whose secret values live in `VaultStore`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env_keys: Vec<String>,
    },
    /// Streamable HTTP MCP endpoint.
    StreamableHttp {
        /// Endpoint URL (`https://`, loopback `http://`, or explicitly confirmed `http://`).
        url: String,
        /// Whether plaintext `http://` to a non-loopback host was explicitly confirmed.
        #[serde(default, skip_serializing_if = "is_false")]
        allow_insecure_http: bool,
        /// HTTP header names (e.g. `"Authorization"`) whose secret values live in `VaultStore`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        header_keys: Vec<String>,
    },
}

impl ExternalMcpTransport {
    /// Environment variable key names configured for a `Stdio` transport.
    #[must_use]
    pub fn env_keys(&self) -> &[String] {
        match self {
            Self::Stdio { env_keys, .. } => env_keys,
            Self::StreamableHttp { .. } => &[],
        }
    }

    /// HTTP header key names configured for a `StreamableHttp` transport.
    #[must_use]
    pub fn header_keys(&self) -> &[String] {
        match self {
            Self::Stdio { .. } => &[],
            Self::StreamableHttp { header_keys, .. } => header_keys,
        }
    }

    /// Whether this server references any Vault-backed env or header key names.
    #[must_use]
    pub fn has_vault_keys(&self) -> bool {
        !self.env_keys().is_empty() || !self.header_keys().is_empty()
    }

    /// Stable short kind label (`"stdio"` or `"streamable_http"`).
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::StreamableHttp { .. } => "streamable_http",
        }
    }
}

/// Per-tool authorization override on an external MCP server (R7).
///
/// Stored as a struct list rather than a JSON map so arbitrary third-party tool
/// names can never collide with storage's `SECRET_KEYS` object-key guard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMcpToolOverride {
    /// Raw tool name as advertised by the external MCP server.
    pub tool_name: String,
    /// Explicit authorization policy for this tool.
    #[serde(default)]
    pub grant: ExternalMcpGrant,
}

/// Non-secret device-local configuration for one external MCP server (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMcpServerConfig {
    /// Stable unique identifier (also keys encrypted secrets in `VaultStore`).
    pub id: ExternalMcpServerId,
    /// User-visible server name shown in Settings and approval cards.
    pub name: String,
    /// Whether this server is enabled for built-in AI Assistant mode. Defaults to `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub enabled: bool,
    /// Transport configuration (`stdio` or `streamable_http`), key names only.
    pub transport: ExternalMcpTransport,
    /// Default approval policy for tools on this server. Defaults to [`ExternalMcpGrant::Ask`].
    #[serde(default)]
    pub default_grant: ExternalMcpGrant,
    /// Optional per-tool approval overrides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_overrides: Vec<ExternalMcpToolOverride>,
    /// Optional request timeout in seconds (`5..=300`; defaults to `30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl ExternalMcpServerConfig {
    /// Creates a disabled server configuration with [`ExternalMcpGrant::Ask`] default policy.
    #[must_use]
    pub fn new(name: impl Into<String>, transport: ExternalMcpTransport) -> Self {
        Self {
            id: ExternalMcpServerId::new(),
            name: name.into(),
            enabled: false,
            transport,
            default_grant: ExternalMcpGrant::Ask,
            tool_overrides: Vec::new(),
            timeout_secs: None,
        }
    }

    /// Effective request timeout in seconds, falling back to [`DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS`].
    #[must_use]
    pub const fn effective_timeout_secs(&self) -> u64 {
        match self.timeout_secs {
            Some(secs) => secs,
            None => DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS,
        }
    }

    /// Effective grant for `tool_name`: the explicit per-tool override when set,
    /// otherwise `self.default_grant`.
    #[must_use]
    pub fn grant_for_tool(&self, tool_name: &str) -> ExternalMcpGrant {
        self.tool_overrides
            .iter()
            .find(|entry| entry.tool_name == tool_name)
            .map_or(self.default_grant, |entry| entry.grant)
    }

    /// Sets or clears a per-tool authorization override.
    pub fn set_tool_grant(
        &mut self,
        tool_name: impl Into<String>,
        grant: Option<ExternalMcpGrant>,
    ) {
        let tool_name = tool_name.into();
        match grant {
            Some(grant) => {
                if let Some(existing) = self
                    .tool_overrides
                    .iter_mut()
                    .find(|entry| entry.tool_name == tool_name)
                {
                    existing.grant = grant;
                } else {
                    self.tool_overrides
                        .push(ExternalMcpToolOverride { tool_name, grant });
                }
            }
            None => {
                self.tool_overrides
                    .retain(|entry| entry.tool_name != tool_name);
            }
        }
    }

    /// Deterministic lowercase ASCII `[a-z0-9_]` slug for namespacing external
    /// tools as `mcp__<slug>__<tool>`.
    #[must_use]
    pub fn slug(&self) -> String {
        let mut slug = String::new();
        let mut prev_sep = true;
        for ch in self.name.chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                prev_sep = false;
            } else if !prev_sep && !slug.is_empty() {
                slug.push('_');
                prev_sep = true;
            }
            if slug.len() >= 24 {
                break;
            }
        }
        while slug.ends_with('_') {
            slug.pop();
        }
        if slug.is_empty() {
            let simple = self.id.as_uuid().simple().to_string();
            format!("srv_{}", &simple[..8])
        } else {
            slug
        }
    }

    /// Validates this external MCP server configuration strictly.
    ///
    /// # Errors
    ///
    /// Returns a human-readable reason when any field is empty, out of range,
    /// duplicated, or uses an invalid/unconfirmed URL.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("an external MCP server needs a name".to_owned());
        }
        if self.name.chars().any(char::is_control) {
            return Err(format!(
                "external MCP server \"{}\" has a control character in its name",
                self.id
            ));
        }
        if name.chars().count() > MAX_EXTERNAL_MCP_NAME_CHARS {
            return Err(format!(
                "external MCP server \"{name}\" name exceeds {MAX_EXTERNAL_MCP_NAME_CHARS} characters"
            ));
        }
        if let Some(secs) = self.timeout_secs
            && !(MIN_EXTERNAL_MCP_TIMEOUT_SECS..=MAX_EXTERNAL_MCP_TIMEOUT_SECS).contains(&secs)
        {
            return Err(format!(
                "external MCP server \"{name}\" timeout_secs ({secs}) must be between {MIN_EXTERNAL_MCP_TIMEOUT_SECS} and {MAX_EXTERNAL_MCP_TIMEOUT_SECS}"
            ));
        }
        match &self.transport {
            ExternalMcpTransport::Stdio {
                command,
                args,
                cwd,
                env_keys,
            } => {
                let cmd = command.trim();
                if cmd.is_empty()
                    || command.chars().any(char::is_control)
                    || cmd.chars().count() > MAX_EXTERNAL_MCP_COMMAND_CHARS
                {
                    return Err(format!(
                        "external MCP server \"{name}\" has an unusable stdio command"
                    ));
                }
                if args.len() > MAX_EXTERNAL_MCP_ARGS {
                    return Err(format!(
                        "external MCP server \"{name}\" has {} args, exceeding {MAX_EXTERNAL_MCP_ARGS}",
                        args.len()
                    ));
                }
                for arg in args {
                    if arg.contains('\0') || arg.chars().count() > MAX_EXTERNAL_MCP_ARG_CHARS {
                        return Err(format!(
                            "external MCP server \"{name}\" has an unusable stdio argument"
                        ));
                    }
                }
                if let Some(cwd) = cwd.as_deref()
                    && (cwd.trim().is_empty()
                        || cwd.chars().any(char::is_control)
                        || cwd.chars().count() > MAX_EXTERNAL_MCP_CWD_CHARS)
                {
                    return Err(format!(
                        "external MCP server \"{name}\" has an unusable working directory"
                    ));
                }
                validate_env_keys(name, env_keys)?;
            }
            ExternalMcpTransport::StreamableHttp {
                url,
                allow_insecure_http,
                header_keys,
            } => {
                check_ai_base_url(url, *allow_insecure_http).map_err(|problem| {
                    format!("external MCP server \"{name}\" has an invalid URL: {problem}")
                })?;
                validate_header_keys(name, header_keys)?;
            }
        }
        if self.tool_overrides.len() > MAX_EXTERNAL_MCP_TOOL_OVERRIDES {
            return Err(format!(
                "external MCP server \"{name}\" has {} tool overrides, exceeding {MAX_EXTERNAL_MCP_TOOL_OVERRIDES}",
                self.tool_overrides.len()
            ));
        }
        let mut seen_tools = HashSet::new();
        for entry in &self.tool_overrides {
            let tool = entry.tool_name.trim();
            if tool.is_empty()
                || tool != entry.tool_name
                || tool.chars().any(|ch| ch.is_control() || ch.is_whitespace())
                || tool.chars().count() > MAX_EXTERNAL_MCP_TOOL_NAME_CHARS
            {
                return Err(format!(
                    "external MCP server \"{name}\" has an unusable tool override name"
                ));
            }
            if !seen_tools.insert(tool) {
                return Err(format!(
                    "external MCP server \"{name}\" has duplicate tool override \"{tool}\""
                ));
            }
        }
        Ok(())
    }
}

fn validate_env_keys(server_name: &str, keys: &[String]) -> Result<(), String> {
    if keys.len() > MAX_EXTERNAL_MCP_KEYS_PER_SERVER {
        return Err(format!(
            "external MCP server \"{server_name}\" has {} env keys, exceeding {MAX_EXTERNAL_MCP_KEYS_PER_SERVER}",
            keys.len()
        ));
    }
    let mut seen = HashSet::new();
    for key in keys {
        if key.is_empty()
            || key.contains('=')
            || key.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            || key.chars().count() > MAX_EXTERNAL_MCP_KEY_NAME_CHARS
        {
            return Err(format!(
                "external MCP server \"{server_name}\" has an unusable env key name"
            ));
        }
        if !seen.insert(key.as_str()) {
            return Err(format!(
                "external MCP server \"{server_name}\" lists duplicate env key \"{key}\""
            ));
        }
    }
    Ok(())
}

fn validate_header_keys(server_name: &str, keys: &[String]) -> Result<(), String> {
    if keys.len() > MAX_EXTERNAL_MCP_KEYS_PER_SERVER {
        return Err(format!(
            "external MCP server \"{server_name}\" has {} header keys, exceeding {MAX_EXTERNAL_MCP_KEYS_PER_SERVER}",
            keys.len()
        ));
    }
    let mut seen = HashSet::new();
    for key in keys {
        let valid_token = !key.is_empty()
            && key.chars().count() <= MAX_EXTERNAL_MCP_KEY_NAME_CHARS
            && key.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#'
                            | b'$'
                            | b'%'
                            | b'&'
                            | b'\''
                            | b'*'
                            | b'+'
                            | b'-'
                            | b'.'
                            | b'^'
                            | b'_'
                            | b'`'
                            | b'|'
                            | b'~'
                    )
            });
        if !valid_token {
            return Err(format!(
                "external MCP server \"{server_name}\" has an invalid HTTP header name"
            ));
        }
        if !seen.insert(key.to_ascii_lowercase()) {
            return Err(format!(
                "external MCP server \"{server_name}\" lists duplicate HTTP header \"{key}\""
            ));
        }
    }
    Ok(())
}

/// Device-local collection of external MCP server definitions (`mcp_clients.json`, R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMcpClientBook {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    servers: Vec<ExternalMcpServerConfig>,
}

impl Default for ExternalMcpClientBook {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalMcpClientBook {
    /// An empty external MCP server book at the current format version.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            version: MCP_CLIENTS_FORMAT_VERSION,
            servers: Vec::new(),
        }
    }

    /// Format version.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// All configured external MCP servers, in stored order.
    #[must_use]
    pub fn servers(&self) -> &[ExternalMcpServerConfig] {
        &self.servers
    }

    /// Number of configured external MCP servers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.servers.len()
    }

    /// Whether no external MCP servers are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Looks up one server by id.
    #[must_use]
    pub fn get(&self, id: ExternalMcpServerId) -> Option<&ExternalMcpServerConfig> {
        self.servers.iter().find(|server| server.id == id)
    }

    /// Mutable lookup for one server by id.
    #[must_use]
    pub fn get_mut(&mut self, id: ExternalMcpServerId) -> Option<&mut ExternalMcpServerConfig> {
        self.servers.iter_mut().find(|server| server.id == id)
    }

    /// Adds or replaces a validated server definition.
    ///
    /// # Errors
    ///
    /// Returns a reason string if validation fails or [`MAX_EXTERNAL_MCP_SERVERS`]
    /// would be exceeded.
    pub fn upsert(&mut self, config: ExternalMcpServerConfig) -> Result<(), String> {
        config.validate()?;
        if let Some(existing) = self.servers.iter_mut().find(|s| s.id == config.id) {
            *existing = config;
            return Ok(());
        }
        if self.servers.len() >= MAX_EXTERNAL_MCP_SERVERS {
            return Err(format!(
                "at most {MAX_EXTERNAL_MCP_SERVERS} external MCP servers can be configured"
            ));
        }
        self.servers.push(config);
        Ok(())
    }

    /// Removes one server by id.
    pub fn remove(&mut self, id: ExternalMcpServerId) -> Option<ExternalMcpServerConfig> {
        let index = self.servers.iter().position(|server| server.id == id)?;
        Some(self.servers.remove(index))
    }

    /// Validates the entire loaded document strictly.
    ///
    /// # Errors
    ///
    /// Returns a reason string on unsupported version, duplicate ids, excessive
    /// server count, or invalid server definitions.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != MCP_CLIENTS_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported ({MCP_CLIENTS_FORMAT_VERSION})",
                self.version
            ));
        }
        if self.servers.len() > MAX_EXTERNAL_MCP_SERVERS {
            return Err(format!(
                "external MCP clients has {} servers, exceeding the {MAX_EXTERNAL_MCP_SERVERS} limit",
                self.servers.len()
            ));
        }
        let mut seen = HashSet::new();
        for server in &self.servers {
            if !seen.insert(server.id) {
                return Err(format!(
                    "two external MCP servers share the id {}",
                    server.id
                ));
            }
            server.validate()?;
        }
        Ok(())
    }
}

/// Device-local atomic store for `mcp_clients.json` (Unix `0o600`, `SECRET_KEYS` guarded).
#[derive(Clone, Debug)]
pub struct ExternalMcpClientStore {
    root: PathBuf,
}

impl ExternalMcpClientStore {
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

    /// The `mcp_clients.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Loads `mcp_clients.json` strictly. A missing file returns an empty book.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, `SECRET_KEYS`, or
    /// validation failure without modifying the file on disk.
    pub fn load(&self) -> Result<ExternalMcpClientBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            MCP_CLIENTS_FORMAT_VERSION,
            LABEL,
            ExternalMcpClientBook::validate,
        )
    }

    /// Loads `mcp_clients.json`, falling back safely to an empty book (zero
    /// enabled servers) while returning any error for UI reporting.
    #[must_use]
    pub fn load_reported(&self) -> (ExternalMcpClientBook, Option<PersistError>) {
        match self.load() {
            Ok(book) => (book, None),
            Err(error) => (ExternalMcpClientBook::new(), Some(error)),
        }
    }

    /// Validates and writes `mcp_clients.json` atomically under [`crate::StorageLock`].
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on validation, encode, or write failure.
    pub fn save(&self, book: &ExternalMcpClientBook) -> Result<(), PersistError> {
        book.validate().map_err(|reason| PersistError::Encode {
            label: LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}
