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

#[cfg(feature = "ui-capture")]
mod capture;
mod editor;
mod focus;
mod page;

use std::sync::Arc;
use std::time::Duration;

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{Context, Div, Entity, FontWeight, SharedString, Window, div, px};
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
use crate::app::copy::{self, mcp_redesign_ux::mcp_redesign_ux_for};
use crate::app::icons::{self, Icon};
use crate::app::mcp::spawn_sftp_operation;
use crate::app::mcp_client::{
    ExternalMcpEditor, ExternalMcpSecretRow, ExternalMcpServerStatus, ExternalMcpTestStatus,
    ExternalMcpTransportKind, format_stdio_args, parse_external_mcp_timeout, parse_stdio_args,
    transport_summary,
};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, spacing};

impl ShelluneView {
    // -----------------------------------------------------------------------
    // External MCP Client Connection & Tool Dispatch Lifecycle (R7)
    // -----------------------------------------------------------------------

    /// Builds an [`ExternalMcpClientConfig`] for `server`, resolving any
    /// Vault-stored env/header secrets. Report missing credentials before
    /// launching a process or starting a network request.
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

        self.ext_mcp_client_config(server, vault_record.as_ref())
            .map_err(ExtMcpSecretResolveError::Problem)
    }

    /// The probe and the live client must use the same transport and secrets.
    fn ext_mcp_client_config(
        &self,
        server: &ExternalMcpServerConfig,
        vault_record: Option<&VaultMcpClientSecretRecord>,
    ) -> Result<ExternalMcpClientConfig, String> {
        let timeout = Duration::from_secs(server.effective_timeout_secs());
        let missing = || {
            mcp_redesign_ux_for(self.workspace.locale())
                .external_credentials_missing
                .to_owned()
        };
        let config = match &server.transport {
            ExternalMcpTransport::Stdio {
                command,
                args,
                cwd,
                env_keys,
            } => {
                let mut env = Vec::with_capacity(env_keys.len());
                for key in env_keys {
                    let val = vault_record
                        .and_then(|r| r.env_value(key))
                        .ok_or_else(missing)?;
                    env.push((key.clone(), val.clone()));
                }
                ExternalMcpClientConfig::stdio(command.clone(), args.clone(), cwd.clone(), env)
            }
            ExternalMcpTransport::StreamableHttp {
                url,
                allow_insecure_http,
                header_keys,
            } => {
                let mut headers = Vec::with_capacity(header_keys.len());
                for key in header_keys {
                    let val = vault_record
                        .and_then(|r| r.header_value(key))
                        .ok_or_else(missing)?;
                    headers.push((key.clone(), val.clone()));
                }
                ExternalMcpClientConfig::streamable_http(url.clone(), *allow_insecure_http, headers)
            }
        };
        Ok(config.with_timeout(timeout))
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
        let rt = self.ext_mcp.runtime_mut(server_id);
        rt.retire_client();
        let generation = rt.generation;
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

        self.ext_mcp.runtime_mut(server_id).status = ExternalMcpServerStatus::Connecting;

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
                            message: mcp_redesign_ux_for(this.workspace.locale())
                                .external_interrupted
                                .to_owned(),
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
        rt.retire_client();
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

    /// Only the named, confirmed server may be removed. Commit the library
    /// first so a disk failure leaves both its live connection and Vault intact.
    fn ext_mcp_remove_server(&mut self, server_id: ExternalMcpServerId, cx: &mut Context<Self>) {
        if self.ext_mcp.pending_remove != Some(server_id) || self.ext_mcp.editor.is_some() {
            return;
        }
        let removed = match self.ext_mcp.library.remove(server_id) {
            Ok(Some(removed)) => removed,
            Err(reason) => {
                self.toast(Tone::Danger, reason, None, cx);
                cx.notify();
                return;
            }
            Ok(None) => return,
        };
        self.ext_mcp_disconnect_server(server_id, cx);
        self.ext_mcp.runtimes.remove(&server_id);
        self.ext_mcp.pending_remove = None;
        self.mcp_client_secrets_forget(server_id, cx);
        let message = mcp_redesign_ux_for(self.workspace.locale()).external_removed;
        self.toast(
            Tone::Positive,
            copy::fill(message, &[("name", &removed.name)]),
            None,
            cx,
        );
        self.ext_mcp_focus("settings.ext_mcp.add");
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
    pub(crate) fn ext_mcp_editor_for_test(&self) -> Option<&ExternalMcpEditor> {
        self.ext_mcp.editor.as_ref()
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
