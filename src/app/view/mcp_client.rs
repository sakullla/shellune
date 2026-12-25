//! External MCP Client lifecycle, Vault v5 credential resolution, async tool
//! dispatch, and Settings UI (R7, R11).
//!
//! Distinct from Shellune's local loopback MCP Server (`src/app/view/mcp.rs`),
//! this module manages user-configured external `stdio` and `Streamable HTTP`
//! MCP servers consumed exclusively by built-in AI Assistant mode.
//!
//! Security & R11 invariants:
//! * Zero ACP (Agent Client Protocol) code or external coding agent hosting.
//! * External servers default to disabled and [`ExternalMcpGrant::Ask`].
//! * Secret env var and HTTP header values live exclusively in `VaultStore` (v5)
//!   and are never echoed in UI labels, error banners, or `mcp_audit.json`.
//! * Crashes, bad commands, network errors, and timeouts isolate failure to the
//!   affected server (`ExternalMcpServerStatus::Error` + `Reconnect`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, SharedString, div, px};
use shellune_core::tool_policy::ExternalMcpGrant;
use shellune_core::{ExternalMcpServerId, SecretString, ai_requires_insecure_http_confirmation};
use shellune_mcp::{
    ExternalMcpClient, ExternalMcpClientConfig, ExternalMcpClientError, ExternalMcpToolCallResult,
    McpBackendError,
};
use shellune_storage::{ExternalMcpServerConfig, ExternalMcpTransport, VaultMcpClientSecretRecord};

use super::ShelluneView;
use super::security::{McpClientFormSave, SecurityPending};
use crate::app::ai::AiVaultKeyError;
use crate::app::components::{self, Variant};
use crate::app::copy::{self, Locale};
use crate::app::icons::{self, Icon};
use crate::app::mcp::spawn_sftp_operation;
use crate::app::mcp_client::{
    ExternalMcpEditor, ExternalMcpSecretRow, ExternalMcpServerStatus, ExternalMcpTestStatus,
    ExternalMcpTransportKind, format_stdio_args, parse_external_mcp_timeout, parse_stdio_args,
    transport_summary,
};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Maximum scrollable height for an expanded external MCP error/stderr box, before zoom.
const EXT_MCP_ERROR_MAX_HEIGHT: f32 = 120.0;

/// Maximum scrollable height for an expanded discovered tools list, before zoom.
const EXT_MCP_TOOLS_MAX_HEIGHT: f32 = 200.0;

/// Width of the timeout input field in the external MCP editor, before zoom.
const EXT_MCP_TIMEOUT_WIDTH: f32 = 112.0;

impl ShelluneView {
    // -----------------------------------------------------------------------
    // External MCP Client Connection & Tool Dispatch Lifecycle (R7)
    // -----------------------------------------------------------------------

    /// Builds an [`ExternalMcpClientConfig`] for `server`, resolving any
    /// Vault-stored env/header secrets. Returns `Err(VaultResolveOutcome)` if
    /// the Vault is locked/opening or unreadable.
    fn ext_mcp_build_client_config(
        &mut self,
        server: &ExternalMcpServerConfig,
        prompt_unlock: bool,
        cx: &mut Context<Self>,
    ) -> Result<ExternalMcpClientConfig, ExtMcpSecretResolveError> {
        let vault_record = if server.transport.has_vault_keys() {
            match self.mcp_client_secret(server.id) {
                Ok(record) => record,
                Err(AiVaultKeyError::Locked) => {
                    if prompt_unlock {
                        let _ = self.security_begin(vec![SecurityPending::McpClientSecrets], cx);
                    }
                    return Err(ExtMcpSecretResolveError::VaultLocked);
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(SecurityPending::McpClientSecrets, cx);
                    return Err(ExtMcpSecretResolveError::VaultLocked);
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    return Err(ExtMcpSecretResolveError::Problem(reason));
                }
            }
        } else {
            None
        };

        let timeout = Duration::from_secs(server.effective_timeout_secs());
        let config = match &server.transport {
            ExternalMcpTransport::Stdio {
                command,
                args,
                cwd,
                env_keys,
            } => {
                let mut env = Vec::with_capacity(env_keys.len());
                for key in env_keys {
                    if let Some(val) = vault_record.as_ref().and_then(|r| r.env_value(key)) {
                        env.push((key.clone(), val.clone()));
                    }
                }
                ExternalMcpClientConfig::stdio(command.clone(), args.clone(), cwd.clone(), env)
                    .with_timeout(timeout)
            }
            ExternalMcpTransport::StreamableHttp {
                url,
                allow_insecure_http,
                header_keys,
            } => {
                let mut headers = Vec::with_capacity(header_keys.len());
                for key in header_keys {
                    if let Some(val) = vault_record.as_ref().and_then(|r| r.header_value(key)) {
                        headers.push((key.clone(), val.clone()));
                    }
                }
                ExternalMcpClientConfig::streamable_http(url.clone(), *allow_insecure_http, headers)
                    .with_timeout(timeout)
            }
        };
        Ok(config)
    }

    /// Connects (or reconnects) one enabled external MCP server asynchronously,
    /// isolating all spawn/network/timeout failures to that server entry (R7).
    pub(super) fn ext_mcp_connect_server(
        &mut self,
        server_id: ExternalMcpServerId,
        prompt_unlock: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.ext_mcp.library.get(server_id).cloned() else {
            return;
        };
        if !server.enabled {
            self.ext_mcp_disconnect_server(server_id, cx);
            return;
        }
        let client_config = match self.ext_mcp_build_client_config(&server, prompt_unlock, cx) {
            Ok(cfg) => cfg,
            Err(ExtMcpSecretResolveError::VaultLocked) => {
                let rt = self.ext_mcp.runtime_mut(server_id);
                rt.status = ExternalMcpServerStatus::VaultLocked;
                cx.notify();
                return;
            }
            Err(ExtMcpSecretResolveError::Problem(message)) => {
                let rt = self.ext_mcp.runtime_mut(server_id);
                rt.status = ExternalMcpServerStatus::Error {
                    message,
                    stderr: None,
                };
                cx.notify();
                return;
            }
        };

        let generation = {
            let rt = self.ext_mcp.runtime_mut(server_id);
            rt.generation = rt.generation.wrapping_add(1);
            if let Some(prev) = rt.client.take() {
                drop(spawn_sftp_operation(async move {
                    prev.shutdown().await;
                    Ok(())
                }));
            }
            rt.status = ExternalMcpServerStatus::Connecting;
            rt.generation
        };

        let rx = spawn_sftp_operation(async move {
            match ExternalMcpClient::connect(client_config).await {
                Ok(client) => {
                    let info = client.server_info().await;
                    match client.list_tools().await {
                        Ok(tools) => {
                            let server_info = info.unwrap_or(shellune_mcp::ExternalMcpServerInfo {
                                protocol_version: "2025-06-18".to_owned(),
                                server_name: None,
                                server_version: None,
                                session_id: None,
                                supports_tools: true,
                            });
                            Ok(Ok((Arc::new(client), server_info, tools)))
                        }
                        Err(err) => {
                            let stderr = client.stderr_snapshot().await;
                            client.shutdown().await;
                            Ok(Err((
                                err.to_string(),
                                (!stderr.is_empty()).then_some(stderr),
                            )))
                        }
                    }
                }
                Err(err) => {
                    let stderr = match &err {
                        ExternalMcpClientError::ProcessExited { stderr, .. }
                            if !stderr.is_empty() =>
                        {
                            Some(stderr.clone())
                        }
                        _ => None,
                    };
                    Ok(Err((err.to_string(), stderr)))
                }
            }
        });

        cx.spawn(async move |view, cx| {
            let res = rx.await;
            let _ = view.update(cx, |this, cx| {
                let still_current = this
                    .ext_mcp
                    .runtime(server_id)
                    .is_some_and(|rt| rt.generation == generation);
                if !still_current {
                    if let Ok(Ok(Ok((client, _, _)))) = res {
                        drop(spawn_sftp_operation(async move {
                            client.shutdown().await;
                            Ok(())
                        }));
                    }
                    return;
                }
                let enabled_now = this
                    .ext_mcp
                    .library
                    .get(server_id)
                    .is_some_and(|s| s.enabled);
                if !enabled_now {
                    if let Ok(Ok(Ok((client, _, _)))) = res {
                        drop(spawn_sftp_operation(async move {
                            client.shutdown().await;
                            Ok(())
                        }));
                    }
                    let rt = this.ext_mcp.runtime_mut(server_id);
                    rt.client = None;
                    rt.status = ExternalMcpServerStatus::Disabled;
                    cx.notify();
                    return;
                }
                match res {
                    Ok(Ok(Ok((client, server_info, tools)))) => {
                        let rt = this.ext_mcp.runtime_mut(server_id);
                        rt.client = Some(client);
                        rt.status = ExternalMcpServerStatus::Connected { server_info, tools };
                        rt.error_expanded = false;
                    }
                    Ok(Ok(Err((message, stderr)))) => {
                        let rt = this.ext_mcp.runtime_mut(server_id);
                        rt.client = None;
                        rt.status = ExternalMcpServerStatus::Error { message, stderr };
                    }
                    Ok(Err(backend_err)) => {
                        let rt = this.ext_mcp.runtime_mut(server_id);
                        rt.client = None;
                        rt.status = ExternalMcpServerStatus::Error {
                            message: backend_err.to_string(),
                            stderr: None,
                        };
                    }
                    Err(_) => {
                        let rt = this.ext_mcp.runtime_mut(server_id);
                        rt.client = None;
                        rt.status = ExternalMcpServerStatus::Error {
                            message: "External MCP connection task was cancelled".to_owned(),
                            stderr: None,
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Cleanly disconnects one external MCP server and kills any child process.
    pub(super) fn ext_mcp_disconnect_server(
        &mut self,
        server_id: ExternalMcpServerId,
        cx: &mut Context<Self>,
    ) {
        let enabled = self
            .ext_mcp
            .library
            .get(server_id)
            .is_some_and(|s| s.enabled);
        let rt = self.ext_mcp.runtime_mut(server_id);
        rt.generation = rt.generation.wrapping_add(1);
        if let Some(client) = rt.client.take() {
            drop(spawn_sftp_operation(async move {
                client.shutdown().await;
                Ok(())
            }));
        }
        rt.status = if enabled {
            ExternalMcpServerStatus::Disconnected
        } else {
            ExternalMcpServerStatus::Disabled
        };
        cx.notify();
    }

    /// Connects all enabled external MCP servers that are currently disconnected
    /// during startup, without prompting interactively for Vault unlock (R7).
    ///
    /// Servers requiring Vault secrets transition to [`ExternalMcpServerStatus::VaultLocked`]
    /// and reconnect automatically once the Vault unlocks via [`Self::ext_mcp_on_vault_unlocked`].
    pub(super) fn ext_mcp_connect_enabled_servers(&mut self, cx: &mut Context<Self>) {
        if !self.mcp.online {
            return;
        }
        let to_connect: Vec<ExternalMcpServerId> = self
            .ext_mcp
            .library
            .servers()
            .iter()
            .filter(|s| {
                s.enabled
                    && matches!(
                        self.ext_mcp.runtime(s.id).map(|rt| &rt.status),
                        None | Some(ExternalMcpServerStatus::Disconnected)
                    )
            })
            .map(|s| s.id)
            .collect();
        for id in to_connect {
            self.ext_mcp_connect_server(id, false, cx);
        }
    }

    /// Reconnects any enabled external MCP servers that were waiting for Vault unlock.
    pub(super) fn ext_mcp_on_vault_unlocked(&mut self, cx: &mut Context<Self>) {
        let waiting: Vec<ExternalMcpServerId> = self
            .ext_mcp
            .library
            .servers()
            .iter()
            .filter(|s| {
                s.enabled
                    && matches!(
                        self.ext_mcp.runtime(s.id).map(|rt| &rt.status),
                        Some(ExternalMcpServerStatus::VaultLocked)
                    )
            })
            .map(|s| s.id)
            .collect();
        for id in waiting {
            self.ext_mcp_connect_server(id, false, cx);
        }
    }

    /// Enables or disables one configured external MCP server, persisting the change
    /// to `mcp_clients.json` and connecting or tearing down its runtime immediately (R7).
    pub(super) fn ext_mcp_toggle_enabled(
        &mut self,
        server_id: ExternalMcpServerId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mut config) = self.ext_mcp.library.get(server_id).cloned() else {
            return;
        };
        if config.enabled == enabled {
            return;
        }
        config.enabled = enabled;
        if let Err(reason) = self.ext_mcp.library.upsert(config) {
            self.toast(Tone::Danger, reason, None, cx);
            cx.notify();
            return;
        }
        if enabled {
            self.ext_mcp_connect_server(server_id, true, cx);
        } else {
            self.ext_mcp_disconnect_server(server_id, cx);
        }
    }

    /// Updates a server's default approval policy (`Never` / `Ask` / `Always`) (R7).
    pub(super) fn ext_mcp_set_server_grant(
        &mut self,
        server_id: ExternalMcpServerId,
        grant: ExternalMcpGrant,
        cx: &mut Context<Self>,
    ) {
        let Some(mut config) = self.ext_mcp.library.get(server_id).cloned() else {
            return;
        };
        if config.default_grant == grant {
            return;
        }
        config.default_grant = grant;
        if let Err(reason) = self.ext_mcp.library.upsert(config) {
            self.toast(Tone::Danger, reason, None, cx);
        }
        cx.notify();
    }

    /// Sets or clears a per-tool authorization override on one external MCP server (R7).
    pub(super) fn ext_mcp_set_tool_grant(
        &mut self,
        server_id: ExternalMcpServerId,
        tool_name: String,
        grant: Option<ExternalMcpGrant>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut config) = self.ext_mcp.library.get(server_id).cloned() else {
            return;
        };
        config.set_tool_grant(tool_name, grant);
        if let Err(reason) = self.ext_mcp.library.upsert(config) {
            self.toast(Tone::Danger, reason, None, cx);
        }
        cx.notify();
    }

    /// Removes a configured external MCP server, disconnects its client, and drops its Vault secrets.
    pub(super) fn ext_mcp_remove_server(
        &mut self,
        server_id: ExternalMcpServerId,
        cx: &mut Context<Self>,
    ) {
        self.ext_mcp_disconnect_server(server_id, cx);
        self.ext_mcp.runtimes.remove(&server_id);
        self.ext_mcp.pending_remove = None;
        if self
            .ext_mcp
            .editor
            .as_ref()
            .is_some_and(|ed| ed.id == Some(server_id))
        {
            self.ext_mcp.editor = None;
        }
        if let Err(reason) = self.ext_mcp.library.remove(server_id) {
            self.toast(Tone::Danger, reason, None, cx);
        } else {
            self.mcp_client_secrets_forget(server_id, cx);
        }
        cx.notify();
    }

    /// Executes one approved tool call on an external MCP server asynchronously,
    /// isolating crashes/timeouts to that server's error state without crashing
    /// or blocking the main app or built-in tools (R7).
    pub(super) fn ext_mcp_call_tool(
        &mut self,
        server_id: ExternalMcpServerId,
        raw_tool_name: String,
        arguments: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<ExternalMcpToolCallResult, McpBackendError>> {
        let Some(client) = self.ext_mcp.client_for(server_id) else {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Err(McpBackendError::Internal {
                reason: "External MCP server is not connected".to_owned(),
            }));
            return rx;
        };
        let generation = self
            .ext_mcp
            .runtime(server_id)
            .map(|rt| rt.generation)
            .unwrap_or(0);
        let (tx, rx) = oneshot::channel();
        let inner_rx = spawn_sftp_operation(async move {
            match client.call_tool(&raw_tool_name, arguments).await {
                Ok(result) => Ok(Ok(result)),
                Err(err) => {
                    let disconnected = matches!(
                        err,
                        ExternalMcpClientError::ProcessExited { .. }
                            | ExternalMcpClientError::TimedOut { .. }
                            | ExternalMcpClientError::NotConnected
                            | ExternalMcpClientError::Transport { .. }
                    );
                    let stderr = match &err {
                        ExternalMcpClientError::ProcessExited { stderr, .. }
                            if !stderr.is_empty() =>
                        {
                            Some(stderr.clone())
                        }
                        _ => {
                            let snap = client.stderr_snapshot().await;
                            (!snap.is_empty()).then_some(snap)
                        }
                    };
                    Ok(Err((err.to_string(), stderr, disconnected)))
                }
            }
        });
        cx.spawn(async move |view, cx| {
            let res = inner_rx.await;
            let _ = view.update(cx, |this, cx| match res {
                Ok(Ok(Ok(result))) => {
                    let _ = tx.send(Ok(result));
                }
                Ok(Ok(Err((message, stderr, disconnected)))) => {
                    if disconnected
                        && this
                            .ext_mcp
                            .runtime(server_id)
                            .is_some_and(|rt| rt.generation == generation)
                    {
                        let rt = this.ext_mcp.runtime_mut(server_id);
                        if let Some(prev) = rt.client.take() {
                            drop(spawn_sftp_operation(async move {
                                prev.shutdown().await;
                                Ok(())
                            }));
                        }
                        rt.status = ExternalMcpServerStatus::Error {
                            message: message.clone(),
                            stderr,
                        };
                        cx.notify();
                    }
                    let _ = tx.send(Err(McpBackendError::Internal { reason: message }));
                }
                Ok(Err(err)) => {
                    let _ = tx.send(Err(err));
                }
                Err(_) => {
                    let _ = tx.send(Err(McpBackendError::Internal {
                        reason: "External MCP tool call was cancelled".to_owned(),
                    }));
                }
            });
        })
        .detach();
        rx
    }

    // -----------------------------------------------------------------------
    // Add / Edit Form & Vault v5 Save Flow (R7)
    // -----------------------------------------------------------------------

    fn new_ext_mcp_secret_row(
        key_text: &str,
        has_stored_value: bool,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> ExternalMcpSecretRow {
        let key_placeholder = match locale {
            Locale::Chinese => "名称（如 Authorization 或 API_KEY）",
            Locale::English => "Key name (e.g. Authorization or API_KEY)",
        };
        let val_placeholder = if has_stored_value {
            match locale {
                Locale::Chinese => "已保存在保险库中（留空保持不变）",
                Locale::English => "Stored in Vault (leave blank to keep)",
            }
        } else {
            match locale {
                Locale::Chinese => "凭据值（加密存入保险库）",
                Locale::English => "Secret value (sealed in Vault)",
            }
        };
        let key = cx.new(|cx| {
            let mut field = TextField::new(key_placeholder, cx);
            if !key_text.is_empty() {
                field.set_text(key_text, cx);
            }
            field
        });
        let value = cx.new(|cx| {
            let mut field = TextField::new(val_placeholder, cx);
            field.set_masked(true, cx);
            field
        });
        ExternalMcpSecretRow {
            key,
            value,
            has_stored_value,
        }
    }

    /// Opens the Add External MCP Server inline editor.
    pub(super) fn ext_mcp_open_add_editor(&mut self, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let name = cx.new(|cx| {
            TextField::new(
                match locale {
                    Locale::Chinese => "服务名称（如 GitHub MCP）",
                    Locale::English => "Server name (e.g. GitHub MCP)",
                },
                cx,
            )
        });
        let command = cx.new(|cx| TextField::new("npx", cx));
        let args =
            cx.new(|cx| TextField::new("-y @modelcontextprotocol/server-filesystem /tmp", cx));
        let cwd = cx.new(|cx| {
            TextField::new(
                match locale {
                    Locale::Chinese => "可选工作目录",
                    Locale::English => "Optional working directory",
                },
                cx,
            )
        });
        let url = cx.new(|cx| TextField::new("https://mcp.example.com/mcp", cx));
        let timeout_secs = cx.new(|cx| TextField::new("30", cx));

        self.ext_mcp.editor = Some(ExternalMcpEditor {
            id: None,
            name,
            transport_kind: ExternalMcpTransportKind::Stdio,
            command,
            args,
            cwd,
            url,
            allow_insecure_http: false,
            timeout_secs,
            default_grant: ExternalMcpGrant::Ask,
            enabled: true,
            secret_rows: Vec::new(),
            problem: None,
            test_status: None,
            test_generation: 0,
        });
        self.ext_mcp.pending_remove = None;
        cx.notify();
    }

    /// Opens the Edit External MCP Server inline editor populated with `server_id`'s
    /// non-secret configuration (never displaying raw secret values).
    pub(super) fn ext_mcp_open_edit_editor(
        &mut self,
        server_id: ExternalMcpServerId,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.ext_mcp.library.get(server_id).cloned() else {
            return;
        };
        let locale = self.workspace.locale();
        let name = cx.new(|cx| {
            let mut f = TextField::new("Server name", cx);
            f.set_text(&server.name, cx);
            f
        });
        let (transport_kind, cmd_val, args_val, cwd_val, url_val, allow_insecure_http, key_names) =
            match &server.transport {
                ExternalMcpTransport::Stdio {
                    command,
                    args,
                    cwd,
                    env_keys,
                } => (
                    ExternalMcpTransportKind::Stdio,
                    command.clone(),
                    format_stdio_args(args),
                    cwd.clone().unwrap_or_default(),
                    String::new(),
                    false,
                    env_keys.clone(),
                ),
                ExternalMcpTransport::StreamableHttp {
                    url,
                    allow_insecure_http,
                    header_keys,
                } => (
                    ExternalMcpTransportKind::StreamableHttp,
                    String::new(),
                    String::new(),
                    String::new(),
                    url.clone(),
                    *allow_insecure_http,
                    header_keys.clone(),
                ),
            };
        let command = cx.new(|cx| {
            let mut f = TextField::new("npx", cx);
            f.set_text(&cmd_val, cx);
            f
        });
        let args = cx.new(|cx| {
            let mut f = TextField::new("Arguments", cx);
            f.set_text(&args_val, cx);
            f
        });
        let cwd = cx.new(|cx| {
            let mut f = TextField::new("Working directory", cx);
            f.set_text(&cwd_val, cx);
            f
        });
        let url = cx.new(|cx| {
            let mut f = TextField::new("https://mcp.example.com/mcp", cx);
            f.set_text(&url_val, cx);
            f
        });
        let timeout_secs = cx.new(|cx| {
            let mut f = TextField::new("30", cx);
            if let Some(secs) = server.timeout_secs {
                f.set_text(secs.to_string(), cx);
            }
            f
        });
        let secret_rows = key_names
            .iter()
            .map(|k| Self::new_ext_mcp_secret_row(k, true, locale, cx))
            .collect();

        self.ext_mcp.editor = Some(ExternalMcpEditor {
            id: Some(server.id),
            name,
            transport_kind,
            command,
            args,
            cwd,
            url,
            allow_insecure_http,
            timeout_secs,
            default_grant: server.default_grant,
            enabled: server.enabled,
            secret_rows,
            problem: None,
            test_status: None,
            test_generation: 0,
        });
        self.ext_mcp.pending_remove = None;
        cx.notify();
    }

    pub(super) fn ext_mcp_close_editor(&mut self, cx: &mut Context<Self>) {
        self.ext_mcp.editor = None;
        cx.notify();
    }

    pub(super) fn ext_mcp_add_secret_row(&mut self, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let row = Self::new_ext_mcp_secret_row("", false, locale, cx);
        if let Some(editor) = self.ext_mcp.editor.as_mut() {
            editor.secret_rows.push(row);
        }
        cx.notify();
    }

    pub(super) fn ext_mcp_remove_secret_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(editor) = self.ext_mcp.editor.as_mut()
            && index < editor.secret_rows.len()
        {
            editor.secret_rows.remove(index);
        }
        cx.notify();
    }

    /// Reads and validates the current [`ExternalMcpEditor`] form into
    /// `(ExternalMcpServerConfig, Option<VaultMcpClientSecretRecord>, bool /*secrets_touched*/)`.
    fn ext_mcp_collect_editor(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<
        (
            ExternalMcpServerConfig,
            Option<VaultMcpClientSecretRecord>,
            bool,
        ),
        String,
    > {
        let Some(editor) = self.ext_mcp.editor.as_ref() else {
            return Err("No external MCP server editor is open".to_owned());
        };
        let id = editor.id.unwrap_or_else(ExternalMcpServerId::new);
        let name = editor.name.read(cx).text().trim().to_owned();
        let timeout_secs = parse_external_mcp_timeout(editor.timeout_secs.read(cx).text())?;
        let transport_kind = editor.transport_kind;
        let command = editor.command.read(cx).text().trim().to_owned();
        let args = parse_stdio_args(editor.args.read(cx).text());
        let cwd_raw = editor.cwd.read(cx).text().trim().to_owned();
        let cwd = (!cwd_raw.is_empty()).then_some(cwd_raw);
        let url = editor.url.read(cx).text().trim().to_owned();
        let allow_insecure_http = editor.allow_insecure_http;
        let default_grant = editor.default_grant;
        let enabled = editor.enabled;

        let mut raw_rows: Vec<(String, String, bool)> =
            Vec::with_capacity(editor.secret_rows.len());
        for row in &editor.secret_rows {
            let key = row.key.read(cx).text().trim().to_owned();
            let val = row.value.read(cx).text().to_owned();
            if key.is_empty() && val.is_empty() {
                continue;
            }
            if key.is_empty() {
                return Err(
                    "Every environment variable or header secret requires a key name".to_owned(),
                );
            }
            if !row.has_stored_value && val.is_empty() {
                return Err(format!(
                    "Secret value for '{key}' cannot be empty (enter a value or remove the row)"
                ));
            }
            raw_rows.push((key, val, row.has_stored_value));
        }

        let existing_server = editor
            .id
            .and_then(|eid| self.ext_mcp.library.get(eid).cloned());
        let tool_overrides = existing_server
            .as_ref()
            .map(|s| s.tool_overrides.clone())
            .unwrap_or_default();

        let key_names: Vec<String> = raw_rows.iter().map(|(k, _, _)| k.clone()).collect();
        let transport = match transport_kind {
            ExternalMcpTransportKind::Stdio => ExternalMcpTransport::Stdio {
                command,
                args,
                cwd,
                env_keys: key_names,
            },
            ExternalMcpTransportKind::StreamableHttp => ExternalMcpTransport::StreamableHttp {
                url,
                allow_insecure_http,
                header_keys: key_names,
            },
        };

        let config = ExternalMcpServerConfig {
            id,
            name,
            enabled,
            transport,
            default_grant,
            tool_overrides,
            timeout_secs,
        };
        config.validate()?;

        // Determine if any secret values need Vault persistence.
        let any_new_value = raw_rows.iter().any(|(_, v, _)| !v.is_empty());
        let had_existing_keys = existing_server
            .as_ref()
            .is_some_and(|s| s.transport.has_vault_keys());
        let keys_changed = existing_server.as_ref().is_some_and(|s| {
            s.transport.env_keys() != config.transport.env_keys()
                || s.transport.header_keys() != config.transport.header_keys()
                || s.transport.kind_str() != config.transport.kind_str()
        });
        let secrets_touched = any_new_value || (had_existing_keys && keys_changed);

        if !secrets_touched && !config.transport.has_vault_keys() {
            return Ok((config, None, false));
        }

        let existing_vault_record = if editor.id.is_some() && had_existing_keys {
            match self.mcp_client_secret(id) {
                Ok(rec) => rec,
                Err(AiVaultKeyError::Locked) => {
                    let _ = self.security_begin(vec![SecurityPending::McpClientSecrets], cx);
                    return Err(
                        "Vault is locked. Unlock the Vault to update stored MCP secrets."
                            .to_owned(),
                    );
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(SecurityPending::McpClientSecrets, cx);
                    return Err("Vault is opening. Try saving again in a moment.".to_owned());
                }
                Err(AiVaultKeyError::Problem(reason)) => return Err(reason),
            }
        } else {
            None
        };

        let mut env_map = BTreeMap::new();
        let mut header_map = BTreeMap::new();
        for (key, val, has_stored) in raw_rows {
            let resolved_secret = if !val.is_empty() {
                Some(SecretString::new(val))
            } else if has_stored {
                match transport_kind {
                    ExternalMcpTransportKind::Stdio => existing_vault_record
                        .as_ref()
                        .and_then(|r| r.env_value(&key))
                        .cloned(),
                    ExternalMcpTransportKind::StreamableHttp => existing_vault_record
                        .as_ref()
                        .and_then(|r| r.header_value(&key))
                        .cloned(),
                }
            } else {
                None
            };
            if let Some(secret) = resolved_secret {
                match transport_kind {
                    ExternalMcpTransportKind::Stdio => {
                        env_map.insert(key, secret);
                    }
                    ExternalMcpTransportKind::StreamableHttp => {
                        header_map.insert(key, secret);
                    }
                }
            }
        }
        let record = VaultMcpClientSecretRecord::new(env_map, header_map);
        let has_secret = !record.is_empty();
        let secret_opt = has_secret.then_some(record);
        Ok((config, secret_opt, secrets_touched || has_secret))
    }

    /// Tests the unsaved editor configuration without mutating stored files.
    pub(super) fn ext_mcp_test_editor(&mut self, cx: &mut Context<Self>) {
        let collected = match self.ext_mcp_collect_editor(cx) {
            Ok(val) => val,
            Err(reason) => {
                let locked = self.vault_locked();
                if let Some(editor) = self.ext_mcp.editor.as_mut() {
                    if locked && reason.contains("Vault is locked") {
                        editor.test_status = Some(ExternalMcpTestStatus::VaultLocked);
                    }
                    editor.problem = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        let (config, secret_opt, _) = collected;
        let timeout = Duration::from_secs(config.effective_timeout_secs());
        let client_cfg = match &config.transport {
            ExternalMcpTransport::Stdio {
                command,
                args,
                cwd,
                env_keys,
            } => {
                let mut env = Vec::new();
                for k in env_keys {
                    if let Some(v) = secret_opt.as_ref().and_then(|r| r.env_value(k)) {
                        env.push((k.clone(), v.clone()));
                    }
                }
                ExternalMcpClientConfig::stdio(command.clone(), args.clone(), cwd.clone(), env)
                    .with_timeout(timeout)
            }
            ExternalMcpTransport::StreamableHttp {
                url,
                allow_insecure_http,
                header_keys,
            } => {
                let mut headers = Vec::new();
                for k in header_keys {
                    if let Some(v) = secret_opt.as_ref().and_then(|r| r.header_value(k)) {
                        headers.push((k.clone(), v.clone()));
                    }
                }
                ExternalMcpClientConfig::streamable_http(url.clone(), *allow_insecure_http, headers)
                    .with_timeout(timeout)
            }
        };

        let gen_id = {
            let Some(editor) = self.ext_mcp.editor.as_mut() else {
                return;
            };
            editor.problem = None;
            editor.test_generation = editor.test_generation.wrapping_add(1);
            editor.test_status = Some(ExternalMcpTestStatus::Running {
                generation: editor.test_generation,
            });
            editor.test_generation
        };
        let rx = spawn_sftp_operation(async move {
            match ExternalMcpClient::connect(client_cfg).await {
                Ok(client) => {
                    let list = client.list_tools().await;
                    client.shutdown().await;
                    match list {
                        Ok(tools) => Ok(Ok(tools.len())),
                        Err(err) => Ok(Err(err.to_string())),
                    }
                }
                Err(err) => Ok(Err(err.to_string())),
            }
        });
        cx.spawn(async move |view, cx| {
            let res = rx.await;
            let _ = view.update(cx, |this, cx| {
                let Some(editor) = this.ext_mcp.editor.as_mut() else {
                    return;
                };
                if editor.test_generation != gen_id {
                    return;
                }
                editor.test_status = Some(match res {
                    Ok(Ok(Ok(tool_count))) => ExternalMcpTestStatus::Succeeded { tool_count },
                    Ok(Ok(Err(message))) => ExternalMcpTestStatus::Failed { message },
                    Ok(Err(err)) => ExternalMcpTestStatus::Failed {
                        message: err.to_string(),
                    },
                    Err(_) => ExternalMcpTestStatus::Failed {
                        message: "Connection test cancelled".to_owned(),
                    },
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves the open External MCP Server editor: seals secrets into Vault v5 first
    /// (when secrets changed), then atomically commits `mcp_clients.json` (R7).
    pub(super) fn ext_mcp_save_editor(&mut self, cx: &mut Context<Self>) {
        let collected = match self.ext_mcp_collect_editor(cx) {
            Ok(val) => val,
            Err(reason) => {
                if let Some(editor) = self.ext_mcp.editor.as_mut() {
                    editor.problem = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        let (config, secret_opt, secrets_touched) = collected;
        let server_id = config.id;
        let should_connect = config.enabled;

        let mut next_book = self.ext_mcp.library.book().clone();
        if let Err(reason) = next_book.upsert(config) {
            self.report_ext_mcp_form_error(reason, cx);
            return;
        }

        let form = McpClientFormSave {
            id: server_id,
            next_book,
            should_connect,
        };
        if secrets_touched {
            self.begin_mcp_client_vault_save(form, secret_opt, cx);
        } else if let Err(reason) = self.finish_ext_mcp_form_save(form, cx) {
            self.report_ext_mcp_form_error(reason, cx);
        }
    }

    /// Commits `mcp_clients.json` after Vault v5 sealing succeeds (or directly when no secrets changed).
    pub(super) fn finish_ext_mcp_form_save(
        &mut self,
        form: McpClientFormSave,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ext_mcp.library.commit_book(form.next_book)?;
        self.ext_mcp.editor = None;
        if form.should_connect {
            self.ext_mcp_connect_server(form.id, true, cx);
        } else {
            self.ext_mcp_disconnect_server(form.id, cx);
        }
        cx.notify();
        Ok(())
    }

    /// Surfaces an External MCP Server save error on the open editor (or toast if closed).
    pub(super) fn report_ext_mcp_form_error(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(editor) = self.ext_mcp.editor.as_mut() {
            editor.problem = Some(message);
        } else {
            self.toast(Tone::Danger, message, None, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Settings UI: External MCP Client Manager (R7)
    // -----------------------------------------------------------------------

    /// Settings page card for managing External MCP Client servers (R7).
    /// Clearly distinguished from Shellune's own loopback MCP Server tab.
    pub(super) fn settings_ext_mcp_clients_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let metrics = self.metrics();

        let mut card = self
            .settings_surface_card("ext-mcp-clients")
            .p(px(0.0))
            .gap(px(0.0))
            .overflow_hidden();

        // Top header row: title + subtitle + Add server action.
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.ext_mcp.header".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(wb.ext_mcp_title),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .child(wb.ext_mcp_subtitle),
                    ),
            )
            .child(
                components::icon_label_button_sized(
                    Icon::Plus,
                    wb.ext_mcp_add,
                    Variant::Primary,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .flex_none()
                .id("settings.ext_mcp.add")
                .debug_selector(|| "settings.ext_mcp.add".to_owned())
                .when_some(
                    self.settings_target_focus("settings.ext_mcp.add"),
                    |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ext_mcp_open_add_editor(cx);
                })),
            );
        card = card.child(header);

        // Vault security note.
        card = card.child(
            div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::BASE))
                .pb(metrics.scale(spacing::SNUG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.ext_mcp.vault_hint".to_owned())
                .child(
                    icons::icon(
                        Icon::Lock,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    )
                    .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(wb.ext_mcp_vault_secret_hint),
                ),
        );

        if let Some(read_problem) = self.ext_mcp.library.read_problem() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .pb(metrics.scale(spacing::SNUG))
                    .child(
                        components::callout_frame(
                            Tone::Danger,
                            "settings.ext_mcp.read_problem",
                            metrics,
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .child(SharedString::from(read_problem.to_owned())),
                        ),
                    ),
            );
        }

        // Inline Add / Edit editor card.
        if let Some(editor) = self.ext_mcp.editor.as_ref() {
            card = card.child(self.settings_ext_mcp_editor(editor, cx));
        }

        // Configured servers list or empty state.
        let servers = self.ext_mcp.library.servers();
        if servers.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::LOOSE))
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.ext_mcp.empty".to_owned())
                    .child(wb.ext_mcp_empty),
            );
        } else {
            for (idx, server) in servers.iter().enumerate() {
                card = card.child(self.settings_ext_mcp_server_row(idx, server, cx));
            }
        }

        card
    }

    fn settings_ext_mcp_editor(&self, editor: &ExternalMcpEditor, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let strings = self.strings();
        let metrics = self.metrics();

        let field_label = |text: &'static str| {
            div()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(text)
        };

        let mut form = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .bg(theme::swatch(palette::RAISED))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "settings.ext_mcp.editor".to_owned());

        // Name field
        form = form.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(field_label(match locale {
                    Locale::Chinese => "服务名称",
                    Locale::English => "Server name",
                }))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "settings.ext_mcp.editor.name".to_owned())
                        .child(editor.name.clone()),
                ),
        );

        // Transport toggle (stdio vs Streamable HTTP)
        let is_stdio = editor.transport_kind == ExternalMcpTransportKind::Stdio;
        form = form.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button(
                        wb.ext_mcp_transport_stdio,
                        if is_stdio {
                            Variant::Primary
                        } else {
                            Variant::Secondary
                        },
                        metrics,
                    )
                    .id("settings.ext_mcp.editor.transport.stdio")
                    .debug_selector(|| "settings.ext_mcp.editor.transport.stdio".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ed) = this.ext_mcp.editor.as_mut() {
                            ed.transport_kind = ExternalMcpTransportKind::Stdio;
                            ed.problem = None;
                            cx.notify();
                        }
                    })),
                )
                .child(
                    components::compact_button(
                        wb.ext_mcp_transport_http,
                        if !is_stdio {
                            Variant::Primary
                        } else {
                            Variant::Secondary
                        },
                        metrics,
                    )
                    .id("settings.ext_mcp.editor.transport.http")
                    .debug_selector(|| "settings.ext_mcp.editor.transport.http".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ed) = this.ext_mcp.editor.as_mut() {
                            ed.transport_kind = ExternalMcpTransportKind::StreamableHttp;
                            ed.problem = None;
                            cx.notify();
                        }
                    })),
                ),
        );

        // Transport-specific fields
        if is_stdio {
            form = form
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .child(field_label(match locale {
                            Locale::Chinese => "启动命令（直接执行，不经过 Shell）",
                            Locale::English => "Command (executed directly, no shell)",
                        }))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .debug_selector(|| "settings.ext_mcp.editor.command".to_owned())
                                .child(editor.command.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .child(field_label(match locale {
                            Locale::Chinese => "参数（按空格或引号分隔）",
                            Locale::English => "Arguments",
                        }))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .debug_selector(|| "settings.ext_mcp.editor.args".to_owned())
                                .child(editor.args.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .child(field_label(match locale {
                            Locale::Chinese => "工作目录（可选）",
                            Locale::English => "Working directory (optional)",
                        }))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .debug_selector(|| "settings.ext_mcp.editor.cwd".to_owned())
                                .child(editor.cwd.clone()),
                        ),
                );
        } else {
            let current_url = editor.url.read(cx).text().to_owned();
            let insecure_host = ai_requires_insecure_http_confirmation(&current_url);
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(field_label(match locale {
                        Locale::Chinese => "端点 URL（HTTPS 或本地回环）",
                        Locale::English => "Endpoint URL (HTTPS or loopback)",
                    }))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .debug_selector(|| "settings.ext_mcp.editor.url".to_owned())
                            .child(editor.url.clone()),
                    ),
            );
            if let Some(host) = insecure_host {
                let checked = editor.allow_insecure_http;
                let label = match locale {
                    Locale::Chinese => format!("确认允许向非回环主机 {host} 使用明文 HTTP"),
                    Locale::English => {
                        format!("Confirm plaintext HTTP to non-loopback host {host}")
                    }
                };
                form = form.child(
                    components::compact_button(
                        if checked {
                            format!("[x] {label}")
                        } else {
                            format!("[ ] {label}")
                        },
                        if checked {
                            Variant::Secondary
                        } else {
                            Variant::Ghost
                        },
                        metrics,
                    )
                    .id("settings.ext_mcp.editor.allow_insecure_http")
                    .debug_selector(|| "settings.ext_mcp.editor.allow_insecure_http".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ed) = this.ext_mcp.editor.as_mut() {
                            ed.allow_insecure_http = !ed.allow_insecure_http;
                            cx.notify();
                        }
                    })),
                );
            }
        }

        // Vault-backed secret env vars / HTTP headers
        let secret_heading = if is_stdio {
            match locale {
                Locale::Chinese => "环境变量凭据（值加密存入保险库）",
                Locale::English => "Environment secrets (sealed in Vault)",
            }
        } else {
            match locale {
                Locale::Chinese => "HTTP 认证 Header（值加密存入保险库）",
                Locale::English => "HTTP auth headers (sealed in Vault)",
            }
        };
        let mut secrets_block = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(field_label(secret_heading))
                    .child(
                        components::icon_label_button_sized(
                            Icon::Plus,
                            match locale {
                                Locale::Chinese => "添加项",
                                Locale::English => "Add secret",
                            },
                            Variant::Ghost,
                            components::ButtonSize::Compact,
                            metrics,
                        )
                        .id("settings.ext_mcp.editor.add_secret")
                        .debug_selector(|| "settings.ext_mcp.editor.add_secret".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ext_mcp_add_secret_row(cx);
                        })),
                    ),
            );
        for (ridx, row) in editor.secret_rows.iter().enumerate() {
            secrets_block = secrets_block.child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .debug_selector(move || format!("settings.ext_mcp.editor.secret.{ridx}"))
                    .child(div().flex_1().min_w_0().child(row.key.clone()))
                    .child(div().flex_1().min_w_0().child(row.value.clone()))
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .flex_none()
                            .id(("settings.ext_mcp.editor.secret.remove", ridx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ext_mcp_remove_secret_row(ridx, cx);
                            })),
                    ),
            );
        }
        form = form.child(secrets_block);

        // Approval policy + Timeout row
        let current_grant = editor.default_grant;
        let policy_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(field_label(wb.ext_mcp_policy_label))
                    .children(ExternalMcpGrant::ALL.into_iter().map(|grant| {
                        let label = ext_mcp_grant_label(wb, grant);
                        let active = current_grant == grant;
                        let g_str = grant.as_str();
                        components::compact_button(
                            label,
                            if active {
                                Variant::Primary
                            } else {
                                Variant::Secondary
                            },
                            metrics,
                        )
                        .id(SharedString::from(format!(
                            "settings.ext_mcp.editor.grant.{g_str}"
                        )))
                        .debug_selector(move || format!("settings.ext_mcp.editor.grant.{g_str}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ed) = this.ext_mcp.editor.as_mut() {
                                ed.default_grant = grant;
                                cx.notify();
                            }
                        }))
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(field_label(match locale {
                        Locale::Chinese => "超时(秒)",
                        Locale::English => "Timeout (s)",
                    }))
                    .child(
                        div()
                            .w(metrics.scale(EXT_MCP_TIMEOUT_WIDTH))
                            .child(editor.timeout_secs.clone()),
                    ),
            );
        form = form.child(policy_row);

        // Test status or inline problem banner
        if let Some(status) = editor.test_status.as_ref() {
            let (tone, text) = match status {
                ExternalMcpTestStatus::Running { .. } => {
                    (Tone::Neutral, wb.ext_mcp_status_connecting.to_owned())
                }
                ExternalMcpTestStatus::Succeeded { tool_count } => (
                    Tone::Positive,
                    format!(
                        "{} · {}",
                        wb.ext_mcp_status_connected,
                        copy::fill(
                            wb.ext_mcp_tools_count,
                            &[("count", &tool_count.to_string())]
                        )
                    ),
                ),
                ExternalMcpTestStatus::Failed { message } => (Tone::Danger, message.clone()),
                ExternalMcpTestStatus::VaultLocked => {
                    (Tone::Warning, wb.sidebar_vault_locked_hint.to_owned())
                }
            };
            form = form.child(
                components::callout_frame(tone, "settings.ext_mcp.editor.test_status", metrics)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .child(SharedString::from(text)),
                    ),
            );
        }
        if let Some(problem) = editor.problem.as_ref() {
            form = form.child(
                components::callout_frame(Tone::Danger, "settings.ext_mcp.editor.problem", metrics)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .child(SharedString::from(problem.clone())),
                    ),
            );
        }

        // Action buttons: Test, Cancel, Save
        form.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .w_full()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button(wb.ext_mcp_test, Variant::Ghost, metrics)
                        .id("settings.ext_mcp.editor.test")
                        .debug_selector(|| "settings.ext_mcp.editor.test".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ext_mcp_test_editor(cx);
                        })),
                )
                .child(div().flex_1())
                .child(
                    components::compact_button(strings.files_cancel, Variant::Secondary, metrics)
                        .id("settings.ext_mcp.editor.cancel")
                        .debug_selector(|| "settings.ext_mcp.editor.cancel".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ext_mcp_close_editor(cx);
                        })),
                )
                .child(
                    components::compact_button(strings.tab_rename_save, Variant::Primary, metrics)
                        .id("settings.ext_mcp.editor.save")
                        .debug_selector(|| "settings.ext_mcp.editor.save".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ext_mcp_save_editor(cx);
                        })),
                ),
        )
    }

    fn settings_ext_mcp_server_row(
        &self,
        idx: usize,
        server: &ExternalMcpServerConfig,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = copy::ux();
        let metrics = self.metrics();
        let server_id = server.id;
        let rt = self.ext_mcp.runtime(server_id);
        let status = rt.map(|r| &r.status);
        let (status_tone, status_label) = match status {
            Some(ExternalMcpServerStatus::Connected { .. }) => {
                (Tone::Positive, wb.ext_mcp_status_connected)
            }
            Some(ExternalMcpServerStatus::Connecting) => {
                (Tone::Accent, wb.ext_mcp_status_connecting)
            }
            Some(ExternalMcpServerStatus::Error { .. }) => (Tone::Danger, wb.ext_mcp_status_error),
            Some(ExternalMcpServerStatus::VaultLocked) => {
                (Tone::Warning, wb.ext_mcp_status_vault_locked)
            }
            _ => (Tone::Neutral, wb.ext_mcp_status_disconnected),
        };
        let tools = status
            .map(ExternalMcpServerStatus::connected_tools)
            .unwrap_or(&[]);
        let transport_chip_label = match &server.transport {
            ExternalMcpTransport::Stdio { .. } => "stdio",
            ExternalMcpTransport::StreamableHttp { .. } => "HTTP",
        };
        let server_meta = status
            .and_then(ExternalMcpServerStatus::server_info)
            .and_then(|info| info.server_name.as_deref())
            .map(str::to_owned);
        let summary = match server_meta {
            Some(meta) if !meta.is_empty() => {
                format!("{} · {meta}", transport_summary(&server.transport))
            }
            _ => transport_summary(&server.transport),
        };
        let enabled = server.enabled;

        let mut row = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(move || format!("settings.ext_mcp.server.{idx}"));

        // Top line: name, transport chip, status, tool count, enable switch
        let top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(components::status_dot(status_tone, metrics))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(move || format!("settings.ext_mcp.server.{idx}.name"))
                            .child(SharedString::from(server.name.clone())),
                    )
                    .child(components::chip(
                        transport_chip_label,
                        Tone::Neutral,
                        metrics,
                    ))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(move || format!("settings.ext_mcp.server.{idx}.status"))
                            .child(status_label),
                    )
                    .when(!tools.is_empty(), |el| {
                        el.child(
                            components::chip(
                                copy::fill(
                                    wb.ext_mcp_tools_count,
                                    &[("count", &tools.len().to_string())],
                                ),
                                Tone::Accent,
                                metrics,
                            )
                            .debug_selector(move || {
                                format!("settings.ext_mcp.server.{idx}.tools_count")
                            }),
                        )
                    }),
            )
            .child(
                components::labelled_switch(
                    enabled,
                    if enabled { ux.notice_on } else { ux.notice_off },
                    "settings.ext_mcp.server.enabled",
                    metrics,
                )
                .id(("settings.ext_mcp.server.enabled", idx))
                .debug_selector(move || format!("settings.ext_mcp.server.{idx}.enabled"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ext_mcp_toggle_enabled(server_id, !enabled, cx);
                })),
            );
        row = row.child(top);

        // Non-secret transport target summary (command or URL, never secrets)
        row = row.child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .font_family(crate::app::terminal::monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(SharedString::from(summary)),
        );

        // Policy + Action buttons row
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(wb.ext_mcp_policy_label),
            );
        for grant in ExternalMcpGrant::ALL {
            let active = server.default_grant == grant;
            let g_str = grant.as_str();
            actions = actions.child(
                components::compact_button(
                    ext_mcp_grant_label(wb, grant),
                    if active {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(SharedString::from(format!(
                    "settings.ext_mcp.server.{idx}.grant.{g_str}"
                )))
                .debug_selector(move || format!("settings.ext_mcp.server.{idx}.grant.{g_str}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ext_mcp_set_server_grant(server_id, grant, cx);
                })),
            );
        }

        actions = actions
            .child(div().flex_1())
            .when(enabled, |el| {
                el.child(
                    components::compact_button(wb.ext_mcp_reconnect, Variant::Secondary, metrics)
                        .id(("settings.ext_mcp.server.reconnect", idx))
                        .debug_selector(move || format!("settings.ext_mcp.server.{idx}.reconnect"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ext_mcp_connect_server(server_id, true, cx);
                        })),
                )
            })
            .when(!tools.is_empty(), |el| {
                let expanded = rt.is_some_and(|r| r.tools_expanded);
                el.child(
                    components::compact_button(
                        copy::fill(
                            wb.ext_mcp_tools_count,
                            &[("count", &tools.len().to_string())],
                        ),
                        Variant::Ghost,
                        metrics,
                    )
                    .id(("settings.ext_mcp.server.tools.toggle", idx))
                    .debug_selector(move || format!("settings.ext_mcp.server.{idx}.tools.toggle"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let entry = this.ext_mcp.runtime_mut(server_id);
                        entry.tools_expanded = !expanded;
                        cx.notify();
                    })),
                )
            })
            .child(
                components::compact_button(wb.ext_mcp_edit, Variant::Ghost, metrics)
                    .id(("settings.ext_mcp.server.edit", idx))
                    .debug_selector(move || format!("settings.ext_mcp.server.{idx}.edit"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ext_mcp_open_edit_editor(server_id, cx);
                    })),
            )
            .child(
                components::compact_button(wb.ext_mcp_remove, Variant::Ghost, metrics)
                    .id(("settings.ext_mcp.server.remove", idx))
                    .debug_selector(move || format!("settings.ext_mcp.server.{idx}.remove"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ext_mcp_remove_server(server_id, cx);
                    })),
            );
        row = row.child(actions);

        // Error banner with collapsible detail & Reconnect action
        if let Some(ExternalMcpServerStatus::Error { message, stderr }) = status {
            let expanded = rt.is_some_and(|r| r.error_expanded);
            let mut err_card =
                components::callout_frame(Tone::Danger, "settings.ext_mcp.server.error", metrics)
                    .flex_col()
                    .items_start()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .w_full()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .child(SharedString::from(message.clone())),
                            )
                            .when(stderr.is_some(), |el| {
                                el.child(
                                    components::compact_button(
                                        wb.ext_mcp_view_error,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .id(("settings.ext_mcp.server.view_error", idx))
                                    .debug_selector(move || {
                                        format!("settings.ext_mcp.server.{idx}.view_error")
                                    })
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let entry = this.ext_mcp.runtime_mut(server_id);
                                            entry.error_expanded = !expanded;
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    );
            if expanded && let Some(stderr_text) = stderr {
                err_card = err_card.child(
                    div()
                        .id(("settings.ext_mcp.server.stderr", idx))
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(EXT_MCP_ERROR_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(SharedString::from(stderr_text.clone())),
                );
            }
            row = row.child(err_card);
        } else if matches!(status, Some(ExternalMcpServerStatus::VaultLocked)) {
            row = row.child(
                components::callout_frame(
                    Tone::Warning,
                    "settings.ext_mcp.server.vault_locked",
                    metrics,
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .child(wb.ext_mcp_vault_locked_detail),
                ),
            );
        }

        // Expanded discovered tools list with per-tool grant override
        if rt.is_some_and(|r| r.tools_expanded) && !tools.is_empty() {
            let mut list = div()
                .id(("settings.ext_mcp.server.tools.list", idx))
                .debug_selector(move || format!("settings.ext_mcp.server.{idx}.tools.list"))
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(EXT_MCP_TOOLS_MAX_HEIGHT))
                .overflow_y_scroll()
                .gap(metrics.scale(spacing::HAIRLINE))
                .p(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .bg(theme::swatch(palette::CANVAS));
            for (tidx, tool) in tools.iter().enumerate() {
                let effective = server.grant_for_tool(&tool.name);
                let raw_name = tool.name.clone();
                list = list.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .font_family(crate::app::terminal::monospace_family())
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(tool.name.clone())),
                                )
                                .when(!tool.description.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_MUTED))
                                            .whitespace_normal()
                                            .child(SharedString::from(tool.description.clone())),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .children(ExternalMcpGrant::ALL.into_iter().map(|grant| {
                                    let active = effective == grant;
                                    let tool_name_clone = raw_name.clone();
                                    let g_str = grant.as_str();
                                    components::compact_button(
                                        ext_mcp_grant_label(wb, grant),
                                        if active {
                                            Variant::Secondary
                                        } else {
                                            Variant::Ghost
                                        },
                                        metrics,
                                    )
                                    .id(SharedString::from(format!(
                                        "settings.ext_mcp.server.{idx}.tool.{tidx}.{g_str}"
                                    )))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.ext_mcp_set_tool_grant(
                                                server_id,
                                                tool_name_clone.clone(),
                                                Some(grant),
                                                cx,
                                            );
                                        },
                                    ))
                                })),
                        ),
                );
            }
            row = row.child(list);
        }

        row
    }

    // -----------------------------------------------------------------------
    // Test Seams (R7)
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub(crate) fn ext_mcp_upsert_server_for_test(
        &mut self,
        config: ExternalMcpServerConfig,
        secrets: Option<VaultMcpClientSecretRecord>,
        cx: &mut Context<Self>,
    ) -> Result<ExternalMcpServerId, String> {
        let id = config.id;
        let should_connect = config.enabled;
        let mut next_book = self.ext_mcp.library.book().clone();
        next_book.upsert(config)?;
        let form = McpClientFormSave {
            id,
            next_book,
            should_connect,
        };
        if let Some(record) = secrets.filter(|r| !r.is_empty()) {
            self.begin_mcp_client_vault_save(form, Some(record), cx);
        } else {
            self.finish_ext_mcp_form_save(form, cx)?;
        }
        Ok(id)
    }

    #[cfg(test)]
    pub(crate) fn ext_mcp_status_for_test(
        &self,
        id: ExternalMcpServerId,
    ) -> Option<ExternalMcpServerStatus> {
        self.ext_mcp.runtime(id).map(|rt| rt.status.clone())
    }

    #[cfg(test)]
    pub(crate) fn ext_mcp_active_tool_names_for_test(&self) -> Vec<String> {
        self.ext_mcp
            .active_tool_routes()
            .into_iter()
            .map(|r| r.namespaced_name)
            .collect()
    }
}

enum ExtMcpSecretResolveError {
    VaultLocked,
    Problem(String),
}

fn ext_mcp_grant_label(
    wb: &copy::workbench_ux::WorkbenchUxStrings,
    grant: ExternalMcpGrant,
) -> &'static str {
    match grant {
        ExternalMcpGrant::Never => wb.ext_mcp_policy_deny,
        ExternalMcpGrant::Ask => wb.ext_mcp_policy_ask,
        ExternalMcpGrant::Always => wb.ext_mcp_policy_allow,
    }
}
