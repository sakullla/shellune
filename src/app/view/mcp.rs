//! Local MCP Server controller wiring, `McpBackend` dispatch onto `ShelluneView`,
//! non-blocking window approval banner, and MCP Settings page (R1, R7, R8, R10, R11).

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, SharedString, div};
use shellune_core::{NoteId, SecretString, SessionId, SessionKind, SessionState};
use shellune_mcp::{
    AppendNoteResult, ApprovalOperation, CreateNoteInput, ExecuteCommandResult,
    InsertTerminalResult, McpBackendError, McpCommandBlock, McpCommandBlocksResponse,
    McpHostSummary, McpNoteDetail, McpNoteSearchResponse, McpNoteSummary, McpServer,
    McpServerConfig, McpServerError, McpSessionSummary, SearchNotesQuery, approval_channel,
    enforce_bounded_terminal_text, generate_token, stdio_client_config_json,
    streamable_http_client_config_json,
};
use shellune_storage::{AppSecret, McpSettings};
use uuid::Uuid;

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::layout::{Leaf, Node};
use crate::app::mcp::{GpuiMcpBackend, McpAsyncQueue, McpBackendCall, masked_token_preview};
use crate::app::notes::NoteSaveError;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Width of the loopback port input field on the MCP Settings page, before zoom.
const MCP_PORT_FIELD_WIDTH: f32 = 124.0;

/// Maximum height of the scrollable full-content preview in the approval banner, before zoom.
const MCP_APPROVAL_CONTENT_MAX_HEIGHT: f32 = 160.0;

/// Grace padding added to the UI cleanup timer after the server approval timeout elapses.
const APPROVAL_PRUNE_GRACE: Duration = Duration::from_millis(60);

/// Collects every leaf pane in a tab tree in left-to-right / top-to-bottom order.
fn collect_tab_leaves<'a>(node: &'a Node, out: &mut Vec<&'a Leaf>) {
    match node {
        Node::Leaf(leaf) => out.push(leaf),
        Node::Split { first, second, .. } => {
            collect_tab_leaves(first, out);
            collect_tab_leaves(second, out);
        }
    }
}

/// Parses a UUID-formatted [`SessionId`].
fn parse_session_id(raw: &str) -> Option<SessionId> {
    Uuid::parse_str(raw.trim()).ok().map(SessionId::from_uuid)
}

/// Parses a UUID-formatted [`NoteId`].
fn parse_note_id(raw: &str) -> Option<NoteId> {
    Uuid::parse_str(raw.trim()).ok().map(NoteId::from_uuid)
}

/// Returns the best-effort executable path for `shellune mcp-stdio` client config snippets.
fn current_binary_path() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| "shellune".to_owned())
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // R1 Toggle & Server Lifecycle
    // -----------------------------------------------------------------------

    /// Whether the device-local MCP Server module is enabled in `mcp.json` (R1, R7).
    #[must_use]
    pub fn mcp_enabled(&self) -> bool {
        self.mcp.settings.enabled
    }

    /// Whether the loopback `127.0.0.1` MCP Server is actively listening right now.
    #[must_use]
    pub fn mcp_running(&self) -> bool {
        self.mcp.is_running()
    }

    /// Active loopback Streamable HTTP URL (`http://127.0.0.1:<port>/mcp`), if running.
    #[must_use]
    pub fn mcp_endpoint_url(&self) -> Option<String> {
        self.mcp.endpoint_url()
    }

    /// Localized `mcp.json` read-problem message, when the file on disk could not be read.
    pub(super) fn mcp_read_problem_message(&self) -> Option<String> {
        let problem = self.mcp.read_problem.as_deref()?;
        let strings = copy::mcp_for(self.workspace.locale());
        Some(copy::fill(
            strings.error_read_problem,
            &[("reason", problem)],
        ))
    }

    /// Active MCP error banner text shown on both Feature Modules and MCP Settings pages
    /// (`read_problem` takes precedence over `status_error`). Never contains any secret.
    pub(super) fn mcp_visible_error(&self) -> Option<String> {
        self.mcp_read_problem_message()
            .or_else(|| self.mcp.status_error.clone())
    }

    /// Starts the local MCP Server during startup ONLY if `mcp.json` explicitly
    /// has `enabled: true` and the window is online.
    ///
    /// By default (`enabled: false`), this is a complete no-op and opens zero sockets (R1, R7).
    pub(super) fn mcp_start_if_enabled(&mut self, cx: &mut Context<Self>) {
        if !self.mcp.online {
            return;
        }
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            return;
        }
        if !self.mcp.settings.enabled {
            return;
        }
        self.mcp_start_server(cx);
    }

    /// Toggles the local MCP Server module on or off (R1, R7).
    ///
    /// Turning it off ALWAYS stops loopback listening immediately, disconnects active
    /// clients, cancels every pending approval prompt, and preserves `port` and
    /// `AppSecret::McpToken` — even if persisting `mcp.json` fails.
    pub fn set_mcp_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !enabled {
            // Unconditionally stop listening and cancel pending approvals first (R1).
            self.mcp.stop_server();
            self.mcp.token_revealed = false;
            self.mcp.settings.enabled = false;
            if let Some(msg) = self.mcp_read_problem_message() {
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
            let next = McpSettings::new(false, self.mcp.settings.port);
            if let Err(error) = self.mcp.store.save(&next) {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
                self.mcp.status_error = Some(msg.clone());
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
            self.mcp.settings = next;
            self.mcp.status_error = None;
            cx.notify();
            return;
        }

        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        if self.mcp.settings.enabled && self.mcp.is_running() {
            return;
        }
        let next = McpSettings::new(true, self.mcp.settings.port);
        if let Err(error) = self.mcp.store.save(&next) {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
            self.mcp.status_error = Some(msg.clone());
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        self.mcp.settings = next;
        self.mcp.status_error = None;
        self.mcp_start_server(cx);
        cx.notify();
    }

    /// Cancels any queued `create_note` / `append_note` approval prompts when the
    /// Runbook Notes module is turned off (R1, R8).
    pub(super) fn mcp_cancel_note_approvals(&mut self) {
        let mut remaining =
            std::collections::VecDeque::with_capacity(self.mcp.pending_approvals.len());
        while let Some(pending) = self.mcp.pending_approvals.pop_front() {
            match pending.request().operation {
                ApprovalOperation::CreateNote { .. } | ApprovalOperation::AppendNote { .. } => {
                    let _ = pending.deny(Some(
                        "Runbook notes were disabled in Shellune settings".to_owned(),
                    ));
                }
                _ => remaining.push_back(pending),
            }
        }
        self.mcp.pending_approvals = remaining;
    }

    /// Ensures a device-local Bearer Token exists in memory and `AppSecret::McpToken`.
    fn mcp_ensure_token(&mut self) -> Result<SecretString, String> {
        if let Some(existing) = self.mcp.token.as_ref()
            && !existing.expose().trim().is_empty()
        {
            return Ok(existing.clone());
        }
        match self.secrets.load_app(AppSecret::McpToken) {
            Ok(Some(stored)) if !stored.expose().trim().is_empty() => {
                self.mcp.token = Some(stored.clone());
                self.mcp.token_warning = None;
                return Ok(stored);
            }
            Ok(_) => {}
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                self.mcp.token_warning = Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                ));
            }
        }

        let fresh = generate_token().map_err(|error| error.to_string())?;
        match self.secrets.save_app(AppSecret::McpToken, &fresh) {
            Ok(()) => {
                self.mcp.token_warning = None;
            }
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                self.mcp.token_warning = Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                ));
            }
        }
        self.mcp.token = Some(fresh.clone());
        Ok(fresh)
    }

    /// Binds `127.0.0.1:<port>` via [`McpServer::start_owned`] and attaches the
    /// non-blocking GPUI backend and approval tasks.
    fn mcp_start_server(&mut self, cx: &mut Context<Self>) {
        self.mcp.stop_server();
        self.mcp.status_error = None;

        let token = match self.mcp_ensure_token() {
            Ok(token) => token,
            Err(reason) => {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_bind_failed, &[("reason", &reason)]);
                self.mcp.status_error = Some(msg.clone());
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
        };

        let queue = McpAsyncQueue::new();
        let backend = Arc::new(GpuiMcpBackend::new(Arc::clone(&queue)));
        let (approval_gate, mut approval_rx) = approval_channel();
        let config = McpServerConfig::localhost(self.mcp.settings.port)
            .with_approval_timeout(self.mcp.approval_timeout);

        match McpServer::start_owned(config, token, backend, Arc::new(approval_gate)) {
            Ok(handle) => {
                let backend_queue = Arc::clone(&queue);
                let backend_task = cx.spawn(async move |this, cx| {
                    while let Some(call) = backend_queue.next().await {
                        let ok = this.update(cx, |view, cx| {
                            view.handle_mcp_backend_call(call, cx);
                        });
                        if ok.is_err() {
                            break;
                        }
                    }
                });

                let prune_after = self
                    .mcp
                    .approval_timeout
                    .saturating_add(APPROVAL_PRUNE_GRACE);
                let approval_task = cx.spawn(async move |this, cx| {
                    while let Some(pending) = approval_rx.recv().await {
                        let accepted = this.update(cx, |view, cx| {
                            view.mcp.prune_cancelled_approvals();
                            view.mcp.pending_approvals.push_back(pending);
                            cx.notify();
                            // Schedule non-blocking cleanup once the server's timeout elapses so
                            // timed-out banners disappear even without further user interaction.
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(prune_after).await;
                                let _ = this.update(cx, |view, cx| {
                                    if view.mcp.prune_cancelled_approvals() {
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        });
                        if accepted.is_err() {
                            break;
                        }
                    }
                });

                self.mcp.handle = Some(handle);
                self.mcp.backend_queue = Some(queue);
                self.mcp.backend_task = Some(backend_task);
                self.mcp.approval_task = Some(approval_task);
            }
            Err(error) => {
                queue.close();
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = match error {
                    McpServerError::PortInUse { port } => {
                        copy::fill(strings.error_port_in_use, &[("port", &port.to_string())])
                    }
                    other => {
                        copy::fill(strings.error_bind_failed, &[("reason", &other.to_string())])
                    }
                };
                self.mcp.status_error = Some(msg.clone());
                self.toast(Tone::Danger, msg, None, cx);
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Port, Token Rotation & One-Click Client Config Copy (R7)
    // -----------------------------------------------------------------------

    /// Relabels the MCP port input placeholder on locale change.
    pub(super) fn relabel_mcp_fields(&self, cx: &mut Context<Self>) {
        let strings = copy::mcp_for(self.workspace.locale());
        self.mcp
            .port_field
            .update(cx, |f, cx| f.set_placeholder(strings.port_placeholder, cx));
    }

    /// Applies the port typed into the MCP Settings port field.
    pub fn mcp_apply_port(&mut self, cx: &mut Context<Self>) {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let raw = self.mcp.port_field.read(cx).text().trim().to_owned();
        let parsed = if raw.is_empty() {
            Ok(0u16)
        } else {
            raw.parse::<u16>()
        };
        let Ok(port) = parsed else {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = strings.port_invalid.to_owned();
            self.mcp.status_error = Some(msg.clone());
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        };
        self.mcp_set_port(port, cx);
    }

    /// Switches the loopback port to `0` (automatic free port selection) and restarts if enabled.
    pub fn mcp_use_auto_port(&mut self, cx: &mut Context<Self>) {
        self.mcp.port_field.update(cx, |f, cx| f.set_text("0", cx));
        self.mcp_set_port(0, cx);
    }

    /// Persists `port` to device-local `mcp.json` and restarts the loopback listener if enabled.
    pub fn mcp_set_port(&mut self, port: u16, cx: &mut Context<Self>) {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let next = McpSettings::new(self.mcp.settings.enabled, port);
        if let Err(error) = self.mcp.store.save(&next) {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
            self.mcp.status_error = Some(msg.clone());
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        self.mcp.settings = next;
        self.mcp.status_error = None;
        let text = port.to_string();
        self.mcp
            .port_field
            .update(cx, |f, cx| f.set_text(&text, cx));
        if self.mcp.settings.enabled {
            self.mcp_start_server(cx);
        } else {
            cx.notify();
        }
    }

    /// Generates a fresh random Bearer Token, activates it live on the running server
    /// (immediately invalidating the old token), and persists it in `AppSecret::McpToken` (R7).
    pub fn mcp_rotate_token(&mut self, cx: &mut Context<Self>) {
        let fresh = match generate_token() {
            Ok(token) => token,
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_bind_failed, &[("reason", &error.to_string())]);
                self.mcp.status_error = Some(msg.clone());
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
        };

        if let Some(handle) = self.mcp.handle.as_ref()
            && let Err(error) = handle.rotate_token(fresh.clone())
        {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_bind_failed, &[("reason", &error.to_string())]);
            self.mcp.status_error = Some(msg.clone());
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }

        match self.secrets.save_app(AppSecret::McpToken, &fresh) {
            Ok(()) => {
                self.mcp.token_warning = None;
            }
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                self.mcp.token_warning = Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                ));
            }
        }
        self.mcp.token = Some(fresh);
        let strings = copy::mcp_for(self.workspace.locale());
        self.toast(Tone::Positive, strings.toast_token_rotated, None, cx);
        cx.notify();
    }

    /// Toggles masked vs visible display of the Bearer Token in MCP Settings.
    pub fn mcp_toggle_token_reveal(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_revealed = !self.mcp.token_revealed;
        cx.notify();
    }

    /// Resets Bearer Token reveal when leaving the MCP Settings page.
    pub(super) fn mcp_reset_reveal_if_hidden(&mut self) {
        let visible = self.workspace.destination() == crate::app::nav::Destination::Settings
            && self.settings_nav.current() == super::settings::Item::McpServer;
        if !visible && self.mcp.token_revealed {
            self.mcp.token_revealed = false;
        }
    }

    /// Copies the loopback endpoint URL (non-secret) to the clipboard.
    pub fn mcp_copy_endpoint_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.mcp.endpoint_url() else {
            return;
        };
        self.copy_text(url, cx);
    }

    /// Copies the Bearer Token to the clipboard WITHOUT echoing the secret into a toast.
    pub fn mcp_copy_token(&mut self, cx: &mut Context<Self>) {
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(token.expose().to_owned()));
        let strings = copy::mcp_for(self.workspace.locale());
        self.toast(Tone::Positive, strings.toast_token_copied, None, cx);
    }

    /// Copies a ready-to-paste Streamable HTTP client config JSON snippet WITHOUT echoing
    /// the Bearer Token into any toast (R7).
    pub fn mcp_copy_http_config(&mut self, cx: &mut Context<Self>) {
        let Some(endpoint_url) = self.mcp.endpoint_url() else {
            return;
        };
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let snippet = streamable_http_client_config_json(&endpoint_url, token.expose());
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(snippet));
        let strings = copy::mcp_for(self.workspace.locale());
        self.toast(Tone::Positive, strings.toast_http_config_copied, None, cx);
    }

    /// Copies a ready-to-paste `stdio` bridge client config JSON snippet WITHOUT echoing
    /// the Bearer Token into any toast (R7).
    pub fn mcp_copy_stdio_config(&mut self, cx: &mut Context<Self>) {
        let Some(endpoint_url) = self.mcp.endpoint_url() else {
            return;
        };
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let binary_path = current_binary_path();
        let snippet = stdio_client_config_json(&binary_path, &endpoint_url, token.expose());
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(snippet));
        let strings = copy::mcp_for(self.workspace.locale());
        self.toast(Tone::Positive, strings.toast_stdio_config_copied, None, cx);
    }

    // -----------------------------------------------------------------------
    // Non-Blocking Interactive Approval Actions (R8)
    // -----------------------------------------------------------------------

    /// Approves only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// If `request_id` already timed out or was cancelled before the click landed,
    /// surfaces an expiry toast and prunes cancelled items without touching any
    /// unseen queued approval request.
    pub fn mcp_approve_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        let Some(pos) = self
            .mcp
            .pending_approvals
            .iter()
            .position(|pending| pending.request_id() == request_id)
        else {
            let _ = self.mcp.prune_cancelled_approvals();
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            cx.notify();
            return;
        };
        if let Some(pending) = self.mcp.pending_approvals.remove(pos)
            && !pending.approve()
        {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
        }
        let _ = self.mcp.prune_cancelled_approvals();
        cx.notify();
    }

    /// Rejects only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// Never advances into or mutates an unseen queued approval if `request_id`
    /// already timed out or was cancelled before the click arrived.
    pub fn mcp_deny_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        let Some(pos) = self
            .mcp
            .pending_approvals
            .iter()
            .position(|pending| pending.request_id() == request_id)
        else {
            let _ = self.mcp.prune_cancelled_approvals();
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            cx.notify();
            return;
        };
        if let Some(pending) = self.mcp.pending_approvals.remove(pos)
            && !pending.deny(Some("rejected by user in Shellune window".to_owned()))
        {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
        }
        let _ = self.mcp.prune_cancelled_approvals();
        cx.notify();
    }

    /// Approves the front-most pending MCP approval without pruning first, so an
    /// expired front item never shifts the action onto an unseen queued request.
    #[cfg(test)]
    pub(crate) fn mcp_approve_current_for_test(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.mcp.pending_approvals.pop_front() else {
            cx.notify();
            return;
        };
        if !pending.approve() {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
        }
        let _ = self.mcp.prune_cancelled_approvals();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // McpBackend Dispatch onto Live ShelluneView State (R8, R10)
    // -----------------------------------------------------------------------

    fn handle_mcp_backend_call(&mut self, call: McpBackendCall, cx: &mut Context<Self>) {
        match call {
            McpBackendCall::ListHosts {
                query,
                group,
                reply,
            } => {
                let _ = reply.send(Ok(self.mcp_list_hosts(query, group)));
            }
            McpBackendCall::ListSessions { reply } => {
                let _ = reply.send(Ok(self.mcp_list_sessions(cx)));
            }
            McpBackendCall::ReadTerminalOutput {
                session_id,
                max_lines,
                max_bytes,
                reply,
            } => {
                let _ = reply.send(self.mcp_read_terminal_output(
                    &session_id,
                    max_lines,
                    max_bytes,
                    cx,
                ));
            }
            McpBackendCall::ReadCommandBlocks {
                session_id,
                limit,
                max_output_bytes,
                reply,
            } => {
                let _ = reply.send(self.mcp_read_command_blocks(
                    &session_id,
                    limit,
                    max_output_bytes,
                    cx,
                ));
            }
            McpBackendCall::SearchNotes { query, reply } => {
                let _ = reply.send(self.mcp_search_notes(query));
            }
            McpBackendCall::GetNote { note_id, reply } => {
                let _ = reply.send(self.mcp_get_note(&note_id));
            }
            McpBackendCall::PreflightTerminalSession { session_id, reply } => {
                let _ = reply.send(self.mcp_preflight_terminal_session(&session_id, cx));
            }
            McpBackendCall::PreflightNotesEnabled { reply } => {
                let _ = reply.send(self.mcp_preflight_notes_enabled());
            }
            McpBackendCall::PreflightAppendNote { note_id, reply } => {
                let _ = reply.send(self.mcp_preflight_append_note(&note_id));
            }
            McpBackendCall::InsertTerminalText {
                session_id,
                text,
                reply,
            } => {
                let _ = reply.send(self.mcp_insert_terminal_text(&session_id, &text, cx));
            }
            McpBackendCall::ExecuteTerminalCommand {
                session_id,
                command,
                reply,
            } => {
                let _ = reply.send(self.mcp_execute_terminal_command(&session_id, &command, cx));
            }
            McpBackendCall::CreateNote { input, reply } => {
                let _ = reply.send(self.mcp_create_note(input, cx));
            }
            McpBackendCall::AppendNote {
                note_id,
                addition,
                reply,
            } => {
                let _ = reply.send(self.mcp_append_note(&note_id, &addition, cx));
            }
        }
    }

    fn mcp_list_hosts(&self, query: Option<String>, group: Option<String>) -> Vec<McpHostSummary> {
        let q = query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let g = group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        self.book
            .records()
            .iter()
            .map(McpHostSummary::from_connection)
            .filter(|host| {
                g.as_ref().is_none_or(|needle| {
                    host.group
                        .as_deref()
                        .is_some_and(|grp| grp.to_lowercase().starts_with(needle))
                })
            })
            .filter(|host| {
                q.as_ref().is_none_or(|needle| {
                    host.name.to_lowercase().contains(needle)
                        || host.protocol.to_lowercase().contains(needle)
                        || host
                            .address
                            .as_deref()
                            .is_some_and(|a| a.to_lowercase().contains(needle))
                        || host
                            .group
                            .as_deref()
                            .is_some_and(|grp| grp.to_lowercase().contains(needle))
                })
            })
            .collect()
    }

    fn mcp_list_sessions(&self, cx: &Context<Self>) -> Vec<McpSessionSummary> {
        let mut sessions = Vec::new();
        for tab in self.workspace.layout().tabs() {
            let mut leaves = Vec::new();
            collect_tab_leaves(tab.root(), &mut leaves);
            let split_pane_count = leaves.len();
            let tab_id = tab.id().to_string();
            let custom_tab_title = tab.custom_title().map(str::to_owned);

            for leaf in leaves {
                let Some(session_id) = leaf.session() else {
                    continue;
                };
                let Some(session) = self.workspace.session(session_id) else {
                    continue;
                };
                let (protocol, host_id) = match session.kind() {
                    SessionKind::Local { .. } => ("local", None),
                    SessionKind::Remote { host } => ("ssh", Some(*host)),
                    SessionKind::Serial { host } => ("serial", Some(*host)),
                    SessionKind::Rdp { host } => ("rdp", Some(*host)),
                    SessionKind::Vnc { host } => ("vnc", Some(*host)),
                };
                let host_name = host_id
                    .and_then(|id| self.book.connection(id))
                    .map(|record| record.name().to_owned());
                let terminal = self.pane_for(session_id);
                let supports_terminal_io = terminal.is_some();
                let is_live = if let Some(pane) = terminal {
                    pane.read(cx).is_live()
                } else {
                    matches!(session.state(), SessionState::Connected)
                };
                let title = session.title().to_owned();
                let tab_title = custom_tab_title.clone().unwrap_or_else(|| title.clone());
                sessions.push(McpSessionSummary {
                    session_id: session_id.to_string(),
                    pane_id: leaf.id().to_string(),
                    tab_id: tab_id.clone(),
                    tab_title,
                    title,
                    protocol: protocol.to_owned(),
                    host_id: host_id.map(|id| id.to_string()),
                    host_name,
                    is_live,
                    is_active: self.active == Some(session_id),
                    split_pane_count,
                    supports_terminal_io,
                });
            }
        }
        sessions
    }

    fn resolve_live_terminal(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<
        (
            SessionId,
            gpui::Entity<crate::app::terminal::TerminalPane>,
            String,
        ),
        McpBackendError,
    > {
        let Some(id) = parse_session_id(session_id) else {
            return Err(McpBackendError::SessionNotFound {
                session_id: session_id.to_owned(),
            });
        };
        if self.desktop_for(id).is_some() {
            return Err(McpBackendError::SessionNotTerminal {
                session_id: session_id.to_owned(),
            });
        }
        let Some(pane) = self.pane_for(id).cloned() else {
            if self.workspace.session(id).is_some() {
                return Err(McpBackendError::SessionClosed {
                    session_id: session_id.to_owned(),
                });
            }
            return Err(McpBackendError::SessionNotFound {
                session_id: session_id.to_owned(),
            });
        };
        if !pane.read(cx).is_live() {
            return Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            });
        }
        let label = self
            .workspace
            .session(id)
            .map(|session| session.title().to_owned())
            .unwrap_or_else(|| session_id.to_owned());
        Ok((id, pane, label))
    }

    fn mcp_read_terminal_output(
        &self,
        session_id: &str,
        max_lines: usize,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<shellune_terminal::BoundedTerminalText, McpBackendError> {
        let (_, pane, _) = self.resolve_live_terminal(session_id, cx)?;
        let raw = pane.read(cx).tail_text(max_lines, max_bytes);
        Ok(enforce_bounded_terminal_text(raw, max_lines, max_bytes))
    }

    fn mcp_read_command_blocks(
        &self,
        session_id: &str,
        limit: usize,
        max_output_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<McpCommandBlocksResponse, McpBackendError> {
        let (_, pane, _) = self.resolve_live_terminal(session_id, cx)?;
        let all_blocks = pane.read(cx).command_blocks();
        let total_blocks = all_blocks.len();
        let truncated = total_blocks > limit;
        let start = total_blocks.saturating_sub(limit);
        let blocks = all_blocks[start..]
            .iter()
            .map(|block| McpCommandBlock::from_terminal_block(block, max_output_bytes))
            .collect();
        Ok(McpCommandBlocksResponse {
            session_id: session_id.to_owned(),
            blocks,
            total_blocks,
            truncated,
        })
    }

    fn mcp_search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> Result<McpNoteSearchResponse, McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        let matched = self.notes.book().search(
            &query.query,
            query.tag.as_deref(),
            query.scope_filter.as_ref(),
        );
        let total_matched = matched.len();
        let truncated = total_matched > query.limit;
        let notes = matched
            .into_iter()
            .take(query.limit)
            .map(McpNoteSummary::from_note)
            .collect();
        Ok(McpNoteSearchResponse {
            notes,
            total_matched,
            truncated,
        })
    }

    fn mcp_get_note(&self, note_id: &str) -> Result<McpNoteDetail, McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        let Some(note) = self.notes.get(id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        Ok(McpNoteDetail::from_note(note))
    }

    fn mcp_preflight_terminal_session(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<String, McpBackendError> {
        let (_, _, label) = self.resolve_live_terminal(session_id, cx)?;
        Ok(label)
    }

    fn mcp_preflight_notes_enabled(&self) -> Result<(), McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        Ok(())
    }

    fn mcp_preflight_append_note(&self, note_id: &str) -> Result<String, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        let Some(note) = self.notes.get(id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        Ok(note.title().to_owned())
    }

    fn mcp_insert_terminal_text(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<InsertTerminalResult, McpBackendError> {
        let (_, pane, _) = self.resolve_live_terminal(session_id, cx)?;
        let written = pane.update(cx, |pane, cx| pane.write_mcp_approved(text, false, cx));
        if !written {
            return Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            });
        }
        Ok(InsertTerminalResult {
            session_id: session_id.to_owned(),
            inserted_bytes: text.len(),
            executed: false,
        })
    }

    fn mcp_execute_terminal_command(
        &mut self,
        session_id: &str,
        command: &str,
        cx: &mut Context<Self>,
    ) -> Result<ExecuteCommandResult, McpBackendError> {
        let (_, pane, _) = self.resolve_live_terminal(session_id, cx)?;
        let written = pane.update(cx, |pane, cx| pane.write_mcp_approved(command, true, cx));
        if !written {
            return Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            });
        }
        Ok(ExecuteCommandResult {
            session_id: session_id.to_owned(),
            submitted: true,
            command: command.to_owned(),
            hint: "Command submitted to the live terminal. Call read_terminal_output or read_command_blocks to inspect asynchronous output.".to_owned(),
        })
    }

    fn mcp_create_note(
        &mut self,
        input: CreateNoteInput,
        cx: &mut Context<Self>,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let id = self
            .notes
            .create(input.title, input.tags, input.scope, input.body)
            .map_err(|error| match error {
                NoteSaveError::Problem(problem) => McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                },
                NoteSaveError::Write(reason) => McpBackendError::Internal { reason },
            })?;
        self.note_data_changed(cx);
        self.ensure_selected_note();
        cx.notify();
        let note = self
            .notes
            .get(id)
            .ok_or_else(|| McpBackendError::Internal {
                reason: "created note could not be read back".to_owned(),
            })?;
        Ok(McpNoteDetail::from_note(note))
    }

    fn mcp_append_note(
        &mut self,
        note_id: &str,
        addition: &str,
        cx: &mut Context<Self>,
    ) -> Result<AppendNoteResult, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        if self.notes.get(id).is_none() {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        }
        self.notes
            .append_body(id, addition)
            .map_err(|error| match error {
                NoteSaveError::Problem(problem) => McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                },
                NoteSaveError::Write(reason) => McpBackendError::Internal { reason },
            })?;
        self.note_data_changed(cx);
        cx.notify();
        let title = self
            .notes
            .get(id)
            .map(|note| note.title().to_owned())
            .unwrap_or_default();
        Ok(AppendNoteResult {
            note_id: note_id.to_owned(),
            title,
            appended_bytes: addition.len(),
        })
    }

    // -----------------------------------------------------------------------
    // Non-Blocking Window Approval Banner (R8)
    // -----------------------------------------------------------------------

    /// Non-blocking approval banner drawn above the active destination whenever
    /// an external MCP client requests a write or command-execution tool (R8).
    ///
    /// Never draws a blocking scrim and never steals keyboard focus from the
    /// active terminal or form inputs.
    pub(super) fn mcp_approval_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let pending = self.mcp.pending_approvals.front()?;
        let request = pending.request();
        let request_id = request.request_id;
        let total = self.mcp.pending_approvals.len();
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();

        let is_exec = matches!(
            request.operation,
            ApprovalOperation::ExecuteTerminalCommand { .. }
        );
        let tone = if is_exec { Tone::Danger } else { Tone::Warning };
        let op_icon = match request.operation {
            ApprovalOperation::InsertTerminalText { .. }
            | ApprovalOperation::ExecuteTerminalCommand { .. } => Icon::Terminal,
            ApprovalOperation::CreateNote { .. } | ApprovalOperation::AppendNote { .. } => {
                Icon::Pencil
            }
        };
        let op_label = match request.operation {
            ApprovalOperation::InsertTerminalText { .. } => strings.op_insert_terminal,
            ApprovalOperation::ExecuteTerminalCommand { .. } => strings.op_execute_terminal,
            ApprovalOperation::CreateNote { .. } => strings.op_create_note,
            ApprovalOperation::AppendNote { .. } => strings.op_append_note,
        };
        let caller_label = request.caller.display_label();
        let target_label = request.operation.target_label();
        let tags_label = match &request.operation {
            ApprovalOperation::CreateNote { tags, .. } if !tags.is_empty() => Some(tags.join(", ")),
            _ => None,
        };
        let full_content = request.operation.full_content().to_owned();
        let timeout_hint = copy::fill(
            strings.approval_timeout_hint,
            &[("seconds", &request.timeout_secs.to_string())],
        );

        let approve_label = if is_exec {
            strings.approval_approve_exec
        } else {
            strings.approval_approve
        };
        let approve_variant = if is_exec {
            Variant::Danger
        } else {
            Variant::Primary
        };

        let meta_row = |label: &'static str, value: String, selector: &'static str| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(format!("{label}:"))),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(move || selector.to_owned())
                        .child(SharedString::from(value)),
                )
        };

        let mut header_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(icons::icon(op_icon, metrics.icon_size(), tone.text()))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(strings.approval_title)),
                    )
                    .when(total > 1, |row| {
                        let queue_label = copy::fill(
                            strings.approval_queue,
                            &[("current", "1"), ("total", &total.to_string())],
                        );
                        row.child(components::chip(queue_label, tone, metrics))
                    }),
            );

        let deny_id = SharedString::from(format!("mcp.approval.deny.{request_id}"));
        let approve_id = SharedString::from(format!("mcp.approval.approve.{request_id}"));
        header_row = header_row.child(
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button(strings.approval_deny, Variant::Secondary, metrics)
                        .id(deny_id)
                        .debug_selector(|| "mcp.approval.deny".to_owned())
                        .on_click(cx.listener(move |view, _event, _window, cx| {
                            view.mcp_deny_request(request_id, cx);
                        })),
                )
                .child(
                    components::compact_button(approve_label, approve_variant, metrics)
                        .id(approve_id)
                        .debug_selector(|| "mcp.approval.approve".to_owned())
                        .on_click(cx.listener(move |view, _event, _window, cx| {
                            view.mcp_approve_request(request_id, cx);
                        })),
                ),
        );

        let mut details = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(metrics.scale(spacing::BASE))
            .gap_y(metrics.scale(spacing::HAIRLINE))
            .child(meta_row(
                strings.approval_caller,
                caller_label,
                "mcp.approval.caller",
            ))
            .child(meta_row(
                strings.approval_operation,
                op_label.to_owned(),
                "mcp.approval.operation",
            ))
            .child(meta_row(
                strings.approval_target,
                target_label,
                "mcp.approval.target",
            ));

        if let Some(tags) = tags_label {
            details = details.child(meta_row(strings.approval_tags, tags, "mcp.approval.tags"));
        }

        let content_box = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.approval_content)),
            )
            .child(
                div()
                    .id("mcp.approval.content")
                    .debug_selector(|| "mcp.approval.content".to_owned())
                    .track_scroll(&self.mcp.approval_scroll)
                    .w_full()
                    .max_h(metrics.scale(MCP_APPROVAL_CONTENT_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(theme::swatch(palette::SURFACE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .p(metrics.scale(spacing::TIGHT))
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(full_content)),
            );

        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .flex_none()
                .bg(tone.chip_background())
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::SNUG))
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "mcp.approval.banner".to_owned())
                .child(header_row)
                .child(details)
                .child(content_box)
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(timeout_hint)),
                ),
        )
    }

    // -----------------------------------------------------------------------
    // MCP Settings Page (R1, R7, R11)
    // -----------------------------------------------------------------------

    /// Settings page for the device-local loopback MCP Server (R1, R7, R11).
    pub(super) fn settings_mcp_server_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();

        let running = self.mcp_running();
        let endpoint = self.mcp_endpoint_url();
        let has_error = self.mcp.read_problem.is_some() || self.mcp.status_error.is_some();

        let (status_tone, status_label) = if running {
            (Tone::Positive, strings.status_running)
        } else if has_error {
            (Tone::Danger, strings.status_error)
        } else {
            (Tone::Neutral, strings.status_stopped)
        };

        let mut card = components::card(metrics)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.card.mcp-server".to_owned());

        // 1. Enable switch (R1, defaults off)
        card = card.child(self.settings_row(
            "mcp-enabled",
            strings.module_label,
            strings.module_hint,
            div().child(self.switch_control(
                "settings.mcp.enabled",
                self.mcp_enabled(),
                cx,
                |view, on, cx| view.set_mcp_enabled(on, cx),
            )),
        ));

        // Corrupt / unsupported mcp.json notice (disk file protected)
        if let Some(problem) = &self.mcp.read_problem {
            let text = copy::fill(strings.error_read_problem, &[("reason", problem)]);
            card = card.child(
                div()
                    .w_full()
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(Tone::Danger.chip_background())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .p(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "settings.mcp.read_problem".to_owned())
                    .child(SharedString::from(text)),
            );
        }

        // Operational error (port in use, invalid port, bind/save failure)
        if let Some(err) = &self.mcp.status_error {
            card = card.child(
                div()
                    .w_full()
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(Tone::Danger.chip_background())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .p(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "settings.mcp.error".to_owned())
                    .child(SharedString::from(err.clone())),
            );
        }

        // Keyring fallback warning (if OS credential store rejected save)
        if let Some(warn) = &self.mcp.token_warning {
            card = card.child(
                div()
                    .w_full()
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(Tone::Warning.chip_background())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .p(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .debug_selector(|| "settings.mcp.token_warning".to_owned())
                    .child(SharedString::from(warn.clone())),
            );
        }

        // 2. Listener status badge
        card = card.child(
            self.settings_row(
                "mcp-status",
                strings.status_label,
                "",
                div()
                    .flex()
                    .items_center()
                    .debug_selector(|| "settings.mcp.status".to_owned())
                    .child(components::chip(status_label, status_tone, metrics)),
            ),
        );

        // 3. Endpoint URL + Copy URL button
        let endpoint_control = if let Some(url) = endpoint.clone() {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .min_w_0()
                .child(
                    div()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "settings.mcp.endpoint".to_owned())
                        .child(SharedString::from(url)),
                )
                .child(
                    components::compact_button(strings.copy_url, Variant::Secondary, metrics)
                        .id("settings.mcp.copy.url")
                        .debug_selector(|| "settings.mcp.copy.url".to_owned())
                        .on_click(cx.listener(|view, _event, _window, cx| {
                            view.mcp_copy_endpoint_url(cx);
                        })),
                )
        } else {
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.mcp.endpoint".to_owned())
                .child(SharedString::from(strings.endpoint_stopped))
        };
        card = card.child(self.settings_row(
            "mcp-endpoint",
            strings.endpoint_label,
            strings.endpoint_hint,
            endpoint_control,
        ));

        // 4. Loopback port input + Apply + Auto (0)
        let port_control = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .child(
                div()
                    .w(metrics.scale(MCP_PORT_FIELD_WIDTH))
                    .debug_selector(|| "settings.mcp.port".to_owned())
                    .child(self.mcp.port_field.clone()),
            )
            .child(
                components::compact_button(strings.port_apply, Variant::Secondary, metrics)
                    .id("settings.mcp.port.apply")
                    .debug_selector(|| "settings.mcp.port.apply".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp_apply_port(cx);
                    })),
            )
            .child(
                components::compact_button(strings.port_auto, Variant::Secondary, metrics)
                    .id("settings.mcp.port.auto")
                    .debug_selector(|| "settings.mcp.port.auto".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp_use_auto_port(cx);
                    })),
            );
        card = card.child(self.settings_row(
            "mcp-port",
            strings.port_label,
            strings.port_hint,
            port_control,
        ));

        // 5. Bearer Token (masked by default) + Show/Hide + Copy + Rotate
        let token_text = match self.mcp.token.as_ref() {
            Some(token) if self.mcp.token_revealed => token.expose().to_owned(),
            Some(token) => masked_token_preview(token),
            None => strings.token_unissued.to_owned(),
        };
        let has_token = self.mcp.token.is_some();
        let reveal_label = if self.mcp.token_revealed {
            strings.token_hide
        } else {
            strings.token_show
        };
        let token_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .child(
                div()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(if has_token {
                        theme::swatch(palette::TEXT_PRIMARY)
                    } else {
                        theme::swatch(palette::TEXT_MUTED)
                    })
                    .debug_selector(|| "settings.mcp.token".to_owned())
                    .child(SharedString::from(token_text)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .when(has_token, |row| {
                        row.child(
                            components::compact_button(reveal_label, Variant::Secondary, metrics)
                                .id("settings.mcp.token.reveal")
                                .debug_selector(|| "settings.mcp.token.reveal".to_owned())
                                .on_click(cx.listener(|view, _event, _window, cx| {
                                    view.mcp_toggle_token_reveal(cx);
                                })),
                        )
                        .child(
                            components::compact_button(
                                strings.token_copy,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("settings.mcp.copy.token")
                            .debug_selector(|| "settings.mcp.copy.token".to_owned())
                            .on_click(cx.listener(
                                |view, _event, _window, cx| {
                                    view.mcp_copy_token(cx);
                                },
                            )),
                        )
                    })
                    .child(
                        components::compact_button(
                            strings.token_rotate,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("settings.mcp.token.rotate")
                        .debug_selector(|| "settings.mcp.token.rotate".to_owned())
                        .on_click(cx.listener(
                            |view, _event, _window, cx| {
                                view.mcp_rotate_token(cx);
                            },
                        )),
                    ),
            );
        card = card.child(self.settings_row(
            "mcp-token",
            strings.token_label,
            strings.token_hint,
            token_control,
        ));

        // 6. One-click client config snippets (Streamable HTTP & stdio bridge)
        let copy_http_btn =
            components::compact_button(strings.copy_http_config, Variant::Secondary, metrics)
                .id("settings.mcp.copy.http")
                .debug_selector(|| "settings.mcp.copy.http".to_owned())
                .when(running, |btn| {
                    btn.on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp_copy_http_config(cx);
                    }))
                })
                .when(!running, |btn| {
                    btn.opacity(0.5)
                        .cursor_default()
                        .tooltip(components::tooltip(strings.endpoint_stopped))
                });
        let copy_stdio_btn =
            components::compact_button(strings.copy_stdio_config, Variant::Secondary, metrics)
                .id("settings.mcp.copy.stdio")
                .debug_selector(|| "settings.mcp.copy.stdio".to_owned())
                .when(running, |btn| {
                    btn.on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp_copy_stdio_config(cx);
                    }))
                })
                .when(!running, |btn| {
                    btn.opacity(0.5)
                        .cursor_default()
                        .tooltip(components::tooltip(strings.endpoint_stopped))
                });
        card = card.child(
            self.settings_row(
                "mcp-client-config",
                strings.client_config_label,
                strings.client_config_hint,
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(copy_http_btn)
                    .child(copy_stdio_btn),
            ),
        );

        card
    }

    // -----------------------------------------------------------------------
    // Test Seams
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub(crate) fn mcp_set_approval_timeout_for_test(&mut self, timeout: Duration) {
        self.mcp.approval_timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn mcp_token_for_test(&self) -> Option<String> {
        self.mcp
            .token
            .as_ref()
            .map(|token| token.expose().to_owned())
    }

    #[cfg(test)]
    pub(crate) fn mcp_pending_approval_count_for_test(&self) -> usize {
        self.mcp.pending_approvals.len()
    }

    #[cfg(test)]
    pub(crate) fn mcp_front_approval_id_for_test(&self) -> Option<Uuid> {
        self.mcp
            .pending_approvals
            .front()
            .map(shellune_mcp::PendingApproval::request_id)
    }

    #[cfg(test)]
    pub(crate) fn mcp_front_approval_is_cancelled_for_test(&self) -> bool {
        self.mcp
            .pending_approvals
            .front()
            .is_some_and(shellune_mcp::PendingApproval::is_cancelled)
    }

    #[cfg(test)]
    pub(crate) fn mcp_status_error_for_test(&self) -> Option<String> {
        self.mcp.status_error.clone()
    }

    #[cfg(test)]
    pub(crate) fn mcp_bound_port_for_test(&self) -> Option<u16> {
        self.mcp.bound_port()
    }

    #[cfg(test)]
    pub(crate) fn mcp_last_toast_detail_for_test(&self) -> Option<String> {
        self.last_toast_detail()
    }

    #[cfg(test)]
    pub(crate) fn pane_for_test(
        &self,
        id: SessionId,
    ) -> Option<&gpui::Entity<crate::app::terminal::TerminalPane>> {
        self.pane_for(id)
    }
}
