//! External MCP Client manager, device-local server library, namespaced tool
//! routing, editor form state, and secret-free runtime lifecycle (R7, R11).
//!
//! Strictly distinct from Shellune's local MCP Server (`src/app/mcp.rs`), this
//! module connects built-in AI Assistant mode to user-configured external MCP
//! servers over `stdio` or `Streamable HTTP`. Pure Chat mode exposes zero
//! external tools, and every external tool defaults to [`ExternalMcpGrant::Ask`].
//! Contains zero ACP (Agent Client Protocol) code or external coding agent hosting (R11).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{Entity, FocusHandle, Pixels, SharedString};
use serde_json::Value;
use shellune_core::ExternalMcpServerId;
use shellune_core::tool_policy::{EXTERNAL_MCP_TOOL_PREFIX, ExternalMcpGrant};
use shellune_mcp::{
    ExternalMcpClient, ExternalMcpServerInfo, ExternalMcpTool, redact_sensitive_text,
};
use shellune_storage::{
    DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS, ExternalMcpClientBook, ExternalMcpClientStore,
    ExternalMcpServerConfig, ExternalMcpTransport, MAX_EXTERNAL_MCP_TIMEOUT_SECS,
    MIN_EXTERNAL_MCP_TIMEOUT_SECS,
};

use crate::app::text_field::TextField;

/// Device-local non-secret external MCP server library (`mcp_clients.json`, R7).
#[derive(Clone, Debug)]
pub struct ExternalMcpLibrary {
    store: ExternalMcpClientStore,
    book: ExternalMcpClientBook,
    read_problem: Option<String>,
    write_problem: Option<String>,
}

impl ExternalMcpLibrary {
    /// Loads `mcp_clients.json` strictly without overwriting unreadable files.
    #[must_use]
    pub fn load(store: ExternalMcpClientStore) -> Self {
        let (book, err) = store.load_reported();
        Self {
            store,
            book,
            read_problem: err.map(|e| e.to_string()),
            write_problem: None,
        }
    }

    /// Installs a capture-only server in memory without writing user data.
    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_insert(&mut self, server: ExternalMcpServerConfig) -> Result<(), String> {
        self.book.upsert(server)
    }

    /// Current in-memory server book.
    #[must_use]
    pub fn book(&self) -> &ExternalMcpClientBook {
        &self.book
    }

    /// All configured external MCP servers in stored order.
    #[must_use]
    pub fn servers(&self) -> &[ExternalMcpServerConfig] {
        self.book.servers()
    }

    /// Looks up one server by id.
    #[must_use]
    pub fn get(&self, id: ExternalMcpServerId) -> Option<&ExternalMcpServerConfig> {
        self.book.get(id)
    }

    /// Load problem if `mcp_clients.json` could not be read.
    #[must_use]
    pub fn read_problem(&self) -> Option<&str> {
        self.read_problem.as_deref()
    }

    /// Adds or replaces one server configuration and persists atomically.
    pub fn upsert(&mut self, config: ExternalMcpServerConfig) -> Result<(), String> {
        let mut next = self.book.clone();
        next.upsert(config)?;
        self.commit(next)
    }

    /// Commits a pre-validated book atomically (used after Vault v5 secret save succeeds).
    pub fn commit_book(&mut self, next: ExternalMcpClientBook) -> Result<(), String> {
        self.commit(next)
    }

    /// Removes one server configuration and persists atomically.
    pub fn remove(
        &mut self,
        id: ExternalMcpServerId,
    ) -> Result<Option<ExternalMcpServerConfig>, String> {
        let mut next = self.book.clone();
        let removed = next.remove(id);
        if removed.is_some() {
            self.commit(next)?;
        }
        Ok(removed)
    }

    fn commit(&mut self, next: ExternalMcpClientBook) -> Result<(), String> {
        if let Some(problem) = self.read_problem.clone() {
            let reason = format!("{} · {}", self.store.path().display(), problem.trim());
            self.write_problem = Some(reason.clone());
            return Err(reason);
        }
        match self.store.save(&next) {
            Ok(()) => {
                self.book = next;
                self.write_problem = None;
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                self.write_problem = Some(reason.clone());
                Err(reason)
            }
        }
    }
}

/// Live connection state of one external MCP server (R7).
#[derive(Clone, Debug, Default)]
pub enum ExternalMcpServerStatus {
    /// Server is explicitly disabled by the user.
    #[default]
    Disabled,
    /// Enabled in config, not yet connected.
    Disconnected,
    /// Handshake (`initialize` + `tools/list`) in progress.
    Connecting,
    /// Connected and serving discovered tools.
    Connected {
        /// Negotiated server metadata.
        server_info: ExternalMcpServerInfo,
        /// Discovered tool catalog.
        tools: Vec<ExternalMcpTool>,
    },
    /// Waiting for the user to unlock the Vault to read env/header secrets.
    VaultLocked,
    /// Isolated error (spawn failure, crash, timeout, auth/HTTP/protocol error).
    Error {
        /// Secret-scrubbed error summary.
        message: String,
        /// Optional secret-scrubbed bounded stderr tail (stdio servers).
        stderr: Option<String>,
    },
}

impl ExternalMcpServerStatus {
    /// Discovered tools when currently connected.
    #[must_use]
    pub fn connected_tools(&self) -> &[ExternalMcpTool] {
        match self {
            Self::Connected { tools, .. } => tools,
            _ => &[],
        }
    }

    /// Negotiated server info when currently connected.
    #[must_use]
    pub fn server_info(&self) -> Option<&ExternalMcpServerInfo> {
        match self {
            Self::Connected { server_info, .. } => Some(server_info),
            _ => None,
        }
    }
}

/// Per-server runtime handle, status, and UI disclosure flags.
#[derive(Default)]
pub struct ExternalMcpRuntimeEntry {
    /// Current connection status.
    pub status: ExternalMcpServerStatus,
    /// Live async client handle while connected.
    pub client: Option<Arc<ExternalMcpClient>>,
    /// Monotonic generation token to discard stale async connect/reconnect callbacks.
    pub generation: u64,
    /// Whether the inline error details panel is expanded.
    pub error_expanded: bool,
    /// Whether the discovered tools list is expanded.
    pub tools_expanded: bool,
}

impl ExternalMcpRuntimeEntry {
    /// Retire both a live connection and any still-pending connection result.
    /// A failed Vault lookup on reconnect must leave neither one usable.
    pub fn retire_client(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(client) = self.client.take() {
            drop(crate::app::mcp::spawn_sftp_operation(async move {
                client.shutdown().await;
                Ok(())
            }));
        }
    }
}

/// Resolved external MCP tool exposed to built-in AI Assistant mode (R7).
#[derive(Clone, Debug)]
pub struct ExternalMcpToolRoute {
    /// Namespaced tool name (`mcp__<slug>__<tool>`), guaranteed to satisfy
    /// [`shellune_core::tool_policy::is_external_mcp_tool`].
    pub namespaced_name: String,
    /// Owning external MCP server id.
    pub server_id: ExternalMcpServerId,
    /// Display name of the owning external MCP server.
    pub server_name: String,
    /// Short transport label (`"stdio"` or `"streamable_http"`).
    pub transport_label: &'static str,
    /// Raw tool name advertised by the external server.
    pub raw_tool_name: String,
    /// Full tool metadata discovered from `tools/list`.
    pub tool: ExternalMcpTool,
    /// Effective authorization grant (per-tool override or server default; defaults to `Ask`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub grant: ExternalMcpGrant,
}

/// Transport mode selector in the external MCP server editor form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExternalMcpTransportKind {
    #[default]
    Stdio,
    StreamableHttp,
}

/// One Vault-backed env var or HTTP header row inside [`ExternalMcpEditor`].
pub struct ExternalMcpSecretRow {
    /// Key name (persisted non-secret in `mcp_clients.json`).
    pub key: Entity<TextField>,
    /// Masked secret value (sealed in Vault v5; empty when unchanged on edit).
    pub value: Entity<TextField>,
    /// Original key only. Renaming requires a new value, so a saved secret
    /// cannot silently move to another header or environment variable.
    pub stored_key: Option<String>,
}

/// Result of testing a server configuration inside [`ExternalMcpEditor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalMcpTestStatus {
    /// Connection probe running in background.
    Running { generation: u64 },
    /// Probe succeeded and discovered `tool_count` tools.
    Succeeded { tool_count: usize },
    /// Probe failed with a secret-scrubbed diagnostic message.
    Failed { message: String },
    /// Vault is locked and must be unlocked to test stored secrets.
    VaultLocked,
}

/// Form state for adding or editing one external MCP server in Settings (R7).
pub struct ExternalMcpEditor {
    /// Existing server id, or `None` when adding a new server.
    pub id: Option<ExternalMcpServerId>,
    /// Display name input.
    pub name: Entity<TextField>,
    /// Selected transport (`Stdio` or `StreamableHttp`).
    pub transport_kind: ExternalMcpTransportKind,
    /// Stdio command executable input.
    pub command: Entity<TextField>,
    /// Stdio arguments input (whitespace/quote tokenized into argv).
    pub args: Entity<TextField>,
    /// Optional stdio working directory input.
    pub cwd: Entity<TextField>,
    /// Streamable HTTP endpoint URL input.
    pub url: Entity<TextField>,
    /// Plaintext HTTP consent applies only to this exact endpoint.
    pub confirmed_http_url: Option<String>,
    /// Request timeout in seconds (`5..=300`, empty = default `30`).
    pub timeout_secs: Entity<TextField>,
    /// Default approval policy for tools on this server (defaults to `Ask`).
    pub default_grant: ExternalMcpGrant,
    /// Whether the server is enabled.
    pub enabled: bool,
    /// Vault-backed secret env vars (Stdio) or HTTP headers (StreamableHttp).
    pub secret_rows: Vec<ExternalMcpSecretRow>,
    /// A transport change must never reinterpret headers as process variables.
    /// Keep unsaved rows here until the user switches back or closes the editor.
    pub other_secret_rows: Vec<ExternalMcpSecretRow>,
    /// Selector and localized message for the first invalid field.
    pub invalid_field: Option<(SharedString, String)>,
    /// Inline save error message (secret-free).
    pub problem: Option<String>,
    /// Whether this draft contains changes worth keeping.
    pub dirty: bool,
    /// Cancel requires confirmation for a modified draft.
    pub confirm_discard: bool,
    /// Vault write in progress. Editing resumes if it fails.
    pub saving: bool,
    /// Return to the edited row even in a long list.
    pub previous_offset: Pixels,
    /// Transient connection test result inside the editor.
    pub test_status: Option<ExternalMcpTestStatus>,
}

impl ExternalMcpEditor {
    /// A probe applies to the fields at the time the user started it.
    pub fn changed(&mut self) {
        self.dirty = true;
        self.confirm_discard = false;
        self.problem = None;
        self.invalid_field = None;
        self.test_status = None;
    }
}

/// Tab order is rebuilt from rendered controls, including conditional fields.
#[derive(Default)]
pub struct ExternalMcpFocus {
    pub order: Vec<(SharedString, FocusHandle)>,
    pub previous: HashMap<SharedString, FocusHandle>,
    pub pending: Option<SharedString>,
}

impl ExternalMcpFocus {
    pub fn begin_frame(&mut self) {
        self.previous.clear();
        self.previous.extend(self.order.drain(..));
    }
}

/// Aggregate External MCP Client controller state held on `ShelluneView` (R7).
pub struct ExternalMcpManager {
    /// Device-local non-secret server definitions (`mcp_clients.json`).
    pub library: ExternalMcpLibrary,
    /// Live runtime handles and statuses keyed by server id.
    pub runtimes: HashMap<ExternalMcpServerId, ExternalMcpRuntimeEntry>,
    /// Active Add/Edit form, when open.
    pub editor: Option<ExternalMcpEditor>,
    /// Server id awaiting inline removal confirmation, if any.
    pub pending_remove: Option<ExternalMcpServerId>,
    /// Probe identities must not repeat when one editor replaces another.
    pub next_probe: u64,
    pub focus: RefCell<ExternalMcpFocus>,
}

impl ExternalMcpManager {
    /// Loads device-local external MCP definitions (zero servers enabled by default).
    #[must_use]
    pub fn load(store: ExternalMcpClientStore) -> Self {
        let library = ExternalMcpLibrary::load(store);
        let mut runtimes = HashMap::new();
        for server in library.servers() {
            let status = if server.enabled {
                ExternalMcpServerStatus::Disconnected
            } else {
                ExternalMcpServerStatus::Disabled
            };
            runtimes.insert(
                server.id,
                ExternalMcpRuntimeEntry {
                    status,
                    ..ExternalMcpRuntimeEntry::default()
                },
            );
        }
        Self {
            library,
            runtimes,
            editor: None,
            pending_remove: None,
            next_probe: 0,
            focus: RefCell::default(),
        }
    }

    /// Returns the runtime entry for `id`, if tracked.
    #[must_use]
    pub fn runtime(&self, id: ExternalMcpServerId) -> Option<&ExternalMcpRuntimeEntry> {
        self.runtimes.get(&id)
    }

    /// Returns a mutable runtime entry for `id`, inserting a default entry if absent.
    pub fn runtime_mut(&mut self, id: ExternalMcpServerId) -> &mut ExternalMcpRuntimeEntry {
        self.runtimes.entry(id).or_default()
    }

    /// Computes unique slugs for all configured servers so two servers with the
    /// same display name never collide in `mcp__<slug>__<tool>` routing.
    #[must_use]
    pub fn unique_slugs(&self) -> HashMap<ExternalMcpServerId, String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for server in self.library.servers() {
            *counts.entry(server.slug()).or_insert(0) += 1;
        }
        let mut used: HashSet<String> = HashSet::new();
        let mut out = HashMap::with_capacity(self.library.servers().len());
        for server in self.library.servers() {
            let base = server.slug();
            let candidate =
                if counts.get(&base).copied().unwrap_or(0) <= 1 && used.insert(base.clone()) {
                    base
                } else {
                    let simple = server.id.as_uuid().simple().to_string();
                    let mut disambiguated = format!("{base}_{}", &simple[..6]);
                    if !used.insert(disambiguated.clone()) {
                        disambiguated = format!("{base}_{simple}");
                        used.insert(disambiguated.clone());
                    }
                    disambiguated
                };
            out.insert(server.id, candidate);
        }
        out
    }

    /// Lists all active namespaced tools across currently enabled & connected
    /// external MCP servers (excluding disabled servers and `Never`-granted tools) (R7).
    #[must_use]
    pub fn active_tool_routes(&self) -> Vec<ExternalMcpToolRoute> {
        let slugs = self.unique_slugs();
        let mut routes = Vec::new();
        for server in self.library.servers() {
            if !server.enabled {
                continue;
            }
            let Some(rt) = self.runtimes.get(&server.id) else {
                continue;
            };
            let ExternalMcpServerStatus::Connected { tools, .. } = &rt.status else {
                continue;
            };
            let slug = slugs
                .get(&server.id)
                .cloned()
                .unwrap_or_else(|| server.slug());
            let transport_label = server.transport.kind_str();
            for tool in tools {
                let grant = server.grant_for_tool(&tool.name);
                if grant == ExternalMcpGrant::Never {
                    continue;
                }
                routes.push(ExternalMcpToolRoute {
                    namespaced_name: build_namespaced_tool_name(&slug, &tool.name),
                    server_id: server.id,
                    server_name: server.name.clone(),
                    transport_label,
                    raw_tool_name: tool.name.clone(),
                    tool: tool.clone(),
                    grant,
                });
            }
        }
        routes
    }

    /// Resolves a namespaced `mcp__<slug>__<tool>` name to its owning server and
    /// tool route (including `Never`-granted tools so policy refusal returns a
    /// structured policy denial if the model ever invokes one directly) (R7).
    #[must_use]
    pub fn resolve_tool_route(&self, namespaced_name: &str) -> Option<ExternalMcpToolRoute> {
        if !namespaced_name.starts_with(EXTERNAL_MCP_TOOL_PREFIX) {
            return None;
        }
        let slugs = self.unique_slugs();
        for server in self.library.servers() {
            if !server.enabled {
                continue;
            }
            let Some(rt) = self.runtimes.get(&server.id) else {
                continue;
            };
            let ExternalMcpServerStatus::Connected { tools, .. } = &rt.status else {
                continue;
            };
            let slug = slugs
                .get(&server.id)
                .cloned()
                .unwrap_or_else(|| server.slug());
            let transport_label = server.transport.kind_str();
            for tool in tools {
                let candidate = build_namespaced_tool_name(&slug, &tool.name);
                if candidate == namespaced_name {
                    return Some(ExternalMcpToolRoute {
                        namespaced_name: candidate,
                        server_id: server.id,
                        server_name: server.name.clone(),
                        transport_label,
                        raw_tool_name: tool.name.clone(),
                        tool: tool.clone(),
                        grant: server.grant_for_tool(&tool.name),
                    });
                }
            }
        }
        None
    }

    /// Returns the live client handle for `server_id`, if connected.
    #[must_use]
    pub fn client_for(&self, server_id: ExternalMcpServerId) -> Option<Arc<ExternalMcpClient>> {
        self.runtimes
            .get(&server_id)
            .and_then(|rt| rt.client.as_ref().map(Arc::clone))
    }

    /// Drops and schedules shutdown of every active external MCP client connection.
    pub fn shutdown_all(&mut self) {
        for rt in self.runtimes.values_mut() {
            rt.retire_client();
            if !matches!(rt.status, ExternalMcpServerStatus::Disabled) {
                rt.status = ExternalMcpServerStatus::Disconnected;
            }
        }
    }
}

impl Drop for ExternalMcpManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

/// Builds the canonical namespaced external MCP tool name (`mcp__<slug>__<tool>`).
#[must_use]
pub fn build_namespaced_tool_name(slug: &str, raw_tool_name: &str) -> String {
    let clean_tool: String = raw_tool_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("{EXTERNAL_MCP_TOOL_PREFIX}{slug}__{clean_tool}")
}

/// Parses optional timeout seconds input (`""` -> `None`, else validated `5..=300`).
pub fn parse_external_mcp_timeout(raw: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed.parse::<u64>().map_err(|_| {
        format!(
            "timeout must be an integer between {MIN_EXTERNAL_MCP_TIMEOUT_SECS} and {MAX_EXTERNAL_MCP_TIMEOUT_SECS} seconds"
        )
    })?;
    if !(MIN_EXTERNAL_MCP_TIMEOUT_SECS..=MAX_EXTERNAL_MCP_TIMEOUT_SECS).contains(&parsed) {
        return Err(format!(
            "timeout ({parsed}s) must be between {MIN_EXTERNAL_MCP_TIMEOUT_SECS} and {MAX_EXTERNAL_MCP_TIMEOUT_SECS} seconds (default {DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS}s)"
        ));
    }
    Ok(Some(parsed))
}

/// Splits a stdio arguments string into argv tokens respecting single and double
/// quotes (without invoking any shell).
#[must_use]
pub fn parse_stdio_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(q), c) if c == q => {
                quote = None;
            }
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    if matches!(next, '"' | '\\') {
                        current.push(next);
                    } else {
                        current.push('\\');
                        current.push(next);
                    }
                } else {
                    current.push('\\');
                }
                in_token = true;
            }
            (Some(_), c) => {
                current.push(c);
                in_token = true;
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                in_token = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            (None, c) => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if in_token {
        args.push(current);
    }
    args
}

/// Formats argv entries back into a single editable arguments line.
#[must_use]
pub fn format_stdio_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty()
                || arg
                    .chars()
                    .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\''))
            {
                format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Evaluates whether an external MCP tool invocation should be treated as high risk
/// (preventing automatic execution even under [`ExternalMcpGrant::Always`] and
/// requiring explicit per-call human approval) (R7, R11).
#[must_use]
pub fn external_tool_is_high_risk(tool: &ExternalMcpTool, args: &Value) -> bool {
    if tool.destructive_hint == Some(true) {
        return true;
    }
    if tool.read_only_hint == Some(true) {
        return false;
    }
    let name_lower = tool.name.to_ascii_lowercase();
    let risky_name = [
        "delete",
        "remove",
        "drop",
        "destroy",
        "exec",
        "shell",
        "run_command",
        "sudo",
        "kill",
        "reboot",
        "shutdown",
        "format",
        "wipe",
        "truncate",
        "purge",
        "deploy",
    ]
    .iter()
    .any(|kw| name_lower.contains(kw));
    if risky_name {
        return true;
    }
    // Also check if string arguments look like destructive shell commands.
    let serialized = args.to_string().to_ascii_lowercase();
    serialized.contains("rm -rf")
        || serialized.contains("drop table")
        || serialized.contains("drop database")
        || serialized.contains("/etc/shadow")
        || serialized.contains("mkfs.")
}

/// Redacts any secret-looking values from an external MCP tool arguments JSON string
/// before showing it in an approval card or writing it to `mcp_audit.json` (R7).
#[must_use]
pub fn redact_external_mcp_args(raw: &str) -> String {
    redact_sensitive_text(raw, &[]).text
}

/// Keep command arguments and URL queries off the overview and confirmation screen.
#[must_use]
pub fn transport_summary(transport: &ExternalMcpTransport) -> String {
    match transport {
        ExternalMcpTransport::Stdio { command, .. } => command.clone(),
        ExternalMcpTransport::StreamableHttp { url, .. } => {
            url.split(['?', '#']).next().unwrap_or_default().to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::tool_policy::{ExternalMcpDecision, ToolPolicy, is_external_mcp_tool};

    #[test]
    fn transport_summary_hides_queries_fragments_and_process_arguments() {
        let http = ExternalMcpTransport::StreamableHttp {
            url: "https://example.invalid/mcp?tenant=secret#private".into(),
            allow_insecure_http: false,
            header_keys: vec!["Authorization".into()],
        };
        assert_eq!(transport_summary(&http), "https://example.invalid/mcp");
        let process = ExternalMcpTransport::Stdio {
            command: "docs".into(),
            args: vec!["--profile".into(), "sensitive".into()],
            cwd: Some("/a/private/path".into()),
            env_keys: vec!["API_KEY".into()],
        };
        assert_eq!(transport_summary(&process), "docs");
    }

    #[test]
    fn parse_and_format_stdio_args_round_trips_quotes_and_spaces() {
        let parsed = parse_stdio_args("-y \"@scope/mcp server\" --path '/tmp/a b' plain");
        assert_eq!(
            parsed,
            vec!["-y", "@scope/mcp server", "--path", "/tmp/a b", "plain"]
        );
        let formatted = format_stdio_args(&parsed);
        assert_eq!(parse_stdio_args(&formatted), parsed);
    }

    #[test]
    fn parse_stdio_args_preserves_windows_double_quoted_backslashes_and_escapes() {
        let parsed =
            parse_stdio_args(r#"--script "C:\Program Files\mcp\server.js" "say \"hi\"" "a\\b""#);
        assert_eq!(
            parsed,
            vec![
                "--script",
                r"C:\Program Files\mcp\server.js",
                r#"say "hi""#,
                r"a\b",
            ]
        );
        // Round-tripping through format_stdio_args must preserve the Windows path losslessly.
        let formatted = format_stdio_args(&parsed);
        assert_eq!(parse_stdio_args(&formatted), parsed);
        // Trailing backslash at EOF inside double quotes is preserved rather than dropped.
        assert_eq!(parse_stdio_args(r#""trailing\"#), vec![r"trailing\"]);
    }

    #[test]
    fn namespaced_tool_always_satisfies_external_mcp_prefix_and_defaults_to_ask() {
        let name = build_namespaced_tool_name("github", "create_issue");
        assert_eq!(name, "mcp__github__create_issue");
        assert!(is_external_mcp_tool(&name));

        let policy = ToolPolicy::default();
        assert_eq!(
            policy.decide(&name, None, false),
            shellune_core::tool_policy::PolicyDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(None, None, false),
            ExternalMcpDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Always), None, true),
            ExternalMcpDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Never), None, false),
            ExternalMcpDecision::Deny
        );
    }

    #[test]
    fn external_tool_high_risk_respects_annotations_and_destructive_names() {
        let read_only = ExternalMcpTool {
            name: "delete_cache_stats".to_owned(),
            description: "Read-only stats".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only_hint: Some(true),
            destructive_hint: Some(false),
        };
        assert!(!external_tool_is_high_risk(
            &read_only,
            &serde_json::json!({})
        ));

        let destructive = ExternalMcpTool {
            name: "update_record".to_owned(),
            description: "Destructive".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only_hint: Some(false),
            destructive_hint: Some(true),
        };
        assert!(external_tool_is_high_risk(
            &destructive,
            &serde_json::json!({})
        ));

        let named_exec = ExternalMcpTool {
            name: "run_shell_command".to_owned(),
            description: "Exec".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only_hint: None,
            destructive_hint: None,
        };
        assert!(external_tool_is_high_risk(
            &named_exec,
            &serde_json::json!({})
        ));

        let safe_query = ExternalMcpTool {
            name: "search_issues".to_owned(),
            description: "Search".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only_hint: None,
            destructive_hint: None,
        };
        assert!(!external_tool_is_high_risk(
            &safe_query,
            &serde_json::json!({"q": "nginx"})
        ));
    }

    #[test]
    fn unique_slugs_disambiguate_duplicate_server_names_and_hide_disabled_servers() {
        let dir =
            std::env::temp_dir().join(format!("shellune-ext-mcp-mgr-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ExternalMcpClientStore::at(&dir);
        let mut mgr = ExternalMcpManager::load(store);

        let mut s1 = ExternalMcpServerConfig::new(
            "Ops Tools",
            ExternalMcpTransport::Stdio {
                command: "echo".to_owned(),
                args: Vec::new(),
                cwd: None,
                env_keys: Vec::new(),
            },
        );
        s1.enabled = true;
        let mut s2 = ExternalMcpServerConfig::new(
            "Ops Tools",
            ExternalMcpTransport::Stdio {
                command: "echo".to_owned(),
                args: Vec::new(),
                cwd: None,
                env_keys: Vec::new(),
            },
        );
        s2.enabled = false;
        let id1 = s1.id;
        let id2 = s2.id;
        mgr.library.upsert(s1).expect("upsert s1");
        mgr.library.upsert(s2).expect("upsert s2");

        let info = ExternalMcpServerInfo {
            protocol_version: "2025-06-18".to_owned(),
            server_name: Some("mock".to_owned()),
            server_version: Some("1.0".to_owned()),
            session_id: None,
            supports_tools: true,
        };
        let tool = ExternalMcpTool {
            name: "ping".to_owned(),
            description: "Ping".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only_hint: Some(true),
            destructive_hint: Some(false),
        };
        mgr.runtime_mut(id1).status = ExternalMcpServerStatus::Connected {
            server_info: info.clone(),
            tools: vec![tool.clone()],
        };
        mgr.runtime_mut(id2).status = ExternalMcpServerStatus::Connected {
            server_info: info,
            tools: vec![tool],
        };

        let slugs = mgr.unique_slugs();
        assert_ne!(slugs.get(&id1), slugs.get(&id2));

        // Disabled server s2 must NOT appear in active_tool_routes or resolve_tool_route.
        let routes = mgr.active_tool_routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].server_id, id1);
        assert_eq!(routes[0].grant, ExternalMcpGrant::Ask);
        assert!(mgr.resolve_tool_route(&routes[0].namespaced_name).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
