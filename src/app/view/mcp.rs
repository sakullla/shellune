//! Local MCP Server controller wiring, `McpBackend` dispatch onto `ShelluneView`,
//! non-blocking window approval banner, and MCP Settings page (R1, R7, R8, R10, R11).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    ClickEvent, Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, SharedString,
    Stateful, Window, div, relative,
};
use shellune_core::{NoteId, SecretString, SessionId, SessionKind, SessionState};
use shellune_mcp::{
    APPROVAL_GATED_TOOL_NAMES, AppendNoteResult, ApprovalOperation, CreateNoteInput,
    EXPOSED_TOOL_NAMES, ExecuteCommandResult, InsertTerminalResult, McpBackendError,
    McpCommandBlock, McpCommandBlocksResponse, McpHostSummary, McpNoteDetail,
    McpNoteSearchResponse, McpNoteSummary, McpServer, McpServerConfig, McpServerError,
    McpSessionSummary, SearchNotesQuery, approval_channel, enforce_bounded_terminal_text,
    generate_token, stdio_client_config_json, streamable_http_client_config_json,
};
use shellune_storage::{AppSecret, McpSettings};
use uuid::Uuid;

use super::ShelluneView;
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::layout::{Leaf, Node};
use crate::app::mcp::{
    GpuiMcpBackend, McpAsyncQueue, McpBackendCall, McpStop, masked_token_preview,
};
use crate::app::notes::NoteSaveError;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Width of the loopback port input field on the MCP Settings page, before zoom.
const MCP_PORT_FIELD_WIDTH: f32 = 124.0;

/// Maximum height of the scrollable full-content preview in the approval banner, before zoom.
const MCP_APPROVAL_CONTENT_MAX_HEIGHT: f32 = 160.0;

/// Share of the window column the approval banner may take; its details scroll inside
/// it so the decision footer always stays on screen.
const MCP_APPROVAL_MAX_SHARE: f32 = 0.6;

/// Narrowest the approval footer's timeout sentence gets before the buttons wrap
/// under it, before zoom.
const MCP_APPROVAL_HINT_MIN_WIDTH: f32 = 160.0;

/// Maximum height of the tool list on the settings page, before zoom; a longer list
/// scrolls inside it.
const MCP_TOOLS_MAX_HEIGHT: f32 = 260.0;

/// Grace padding added to the UI cleanup timer after the server approval timeout elapses.
const APPROVAL_PRUNE_GRACE: Duration = Duration::from_millis(60);

/// How often the approval banner repaints its countdown while a request waits.
const APPROVAL_TICK: Duration = Duration::from_secs(1);

/// Approval content longer than this many lines starts folded in the banner.
const APPROVAL_FOLD_LINES: usize = 6;

/// Approval content longer than this many characters starts folded in the banner.
const APPROVAL_FOLD_CHARS: usize = 400;

/// At or below this many seconds left, the approval countdown turns to the danger tone.
const APPROVAL_URGENT_SECS: u64 = 10;

/// Whether approval content is long enough to start folded in the banner.
fn approval_content_is_long(content: &str) -> bool {
    content.lines().count() > APPROVAL_FOLD_LINES || content.chars().count() > APPROVAL_FOLD_CHARS
}

/// The head of long approval content as the folded banner shows it: at most the fold's
/// lines and characters, with an ellipsis that says more follows.
fn folded_approval_content(content: &str) -> String {
    let head: String = content
        .lines()
        .take(APPROVAL_FOLD_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let mut head: String = head.chars().take(APPROVAL_FOLD_CHARS).collect();
    head.push('…');
    head
}

/// The one-line description of an exposed MCP tool on the settings page.
fn mcp_tool_description(strings: &copy::McpStrings, name: &str) -> &'static str {
    match name {
        "list_hosts" => strings.tool_list_hosts,
        "list_sessions" => strings.tool_list_sessions,
        "read_terminal_output" => strings.tool_read_terminal_output,
        "read_command_blocks" => strings.tool_read_command_blocks,
        "search_notes" => strings.tool_search_notes,
        "get_note" => strings.tool_get_note,
        "insert_terminal_text" => strings.tool_insert_terminal_text,
        "execute_terminal_command" => strings.tool_execute_terminal_command,
        "create_note" => strings.tool_create_note,
        "append_note" => strings.tool_append_note,
        _ => "",
    }
}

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

/// Whether what the clipboard reads back is exactly what was written. Line endings are
/// compared loosely, because some platforms store text with CRLF.
fn clipboard_holds(expected: &str, read_back: Option<&str>) -> bool {
    read_back.is_some_and(|read| read.replace("\r\n", "\n") == expected.replace("\r\n", "\n"))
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
                    let request_id = pending.request_id();
                    let _ = pending.deny(Some(
                        "Runbook notes were disabled in Shellune settings".to_owned(),
                    ));
                    self.mcp.remember_settled(request_id);
                }
                _ => remaining.push_back(pending),
            }
        }
        self.mcp.pending_approvals = remaining;
        self.mcp.forget_settled_approvals();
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
                            view.mcp_enqueue_approval(pending, prune_after, cx);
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

    /// Queues one approval prompt from the MCP server: notes when it arrived, starts the
    /// one-second countdown beat, and schedules cleanup once the server's timeout passes
    /// so a timed-out banner disappears without further interaction. Never moves focus.
    fn mcp_enqueue_approval(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        prune_after: Duration,
        cx: &mut Context<Self>,
    ) {
        self.mcp_prune_and_report(cx);
        let now = cx.background_executor().now();
        self.mcp.approval_received.insert(pending.request_id(), now);
        self.mcp.pending_approvals.push_back(pending);
        self.mcp_ensure_approval_ticker(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(prune_after).await;
            let _ = this.update(cx, |view, cx| {
                if view.mcp_prune_and_report(cx) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Drops approvals whose waiting call already ended and says so once, in one toast,
    /// for all the requests that ended since the last time. Returns whether any went.
    fn mcp_prune_and_report(&mut self, cx: &mut Context<Self>) -> bool {
        let pruned = self.mcp.prune_cancelled_approvals();
        if self.mcp.expired_unreported > 0 {
            self.mcp.expired_unreported = 0;
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_ended, None, cx);
        }
        pruned
    }

    /// Starts the one-second repaint beat of the approval countdown unless it already
    /// runs; the beat ends by itself once the queue is empty.
    fn mcp_ensure_approval_ticker(&mut self, cx: &mut Context<Self>) {
        if self.mcp.approval_ticker.is_some() {
            return;
        }
        self.mcp.approval_ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(APPROVAL_TICK).await;
                let waiting = this.update(cx, |view, cx| {
                    view.mcp_prune_and_report(cx);
                    let waiting = !view.mcp.pending_approvals.is_empty();
                    cx.notify();
                    waiting
                });
                if !matches!(waiting, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Seconds left before the server rejects `request_id` on its own, counted from when
    /// the prompt reached this window.
    fn mcp_approval_seconds_left(
        &self,
        request_id: Uuid,
        timeout_secs: u64,
        cx: &Context<Self>,
    ) -> u64 {
        let elapsed = self
            .mcp
            .approval_received
            .get(&request_id)
            .map(|received| {
                cx.background_executor()
                    .now()
                    .saturating_duration_since(*received)
                    .as_secs()
            })
            .unwrap_or(0);
        timeout_secs.saturating_sub(elapsed)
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
        self.mcp.token_rotate_confirm = false;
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

        let strings = copy::mcp_for(self.workspace.locale());
        let saved = match self.secrets.save_app(AppSecret::McpToken, &fresh) {
            Ok(()) => {
                self.mcp.token_warning = None;
                true
            }
            Err(error) => {
                self.mcp.token_warning = Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                ));
                false
            }
        };
        self.mcp.token = Some(fresh);
        // A token kept only in memory is live, but saying "rotated" as a plain success
        // would hide that clients must be set up again after a restart.
        if saved {
            self.toast(Tone::Positive, strings.toast_token_rotated, None, cx);
        } else {
            self.toast(
                Tone::Warning,
                strings.toast_token_rotated_ephemeral,
                None,
                cx,
            );
        }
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
        if !visible {
            self.mcp.token_revealed = false;
            self.mcp.token_rotate_confirm = false;
        }
    }

    /// Writes `text` to the clipboard and reads it back: only a matching read-back is
    /// reported as copied; anything else is a danger toast that never names the text,
    /// which may hold the token. Returns whether the copy held.
    fn mcp_copy_verified(
        &mut self,
        text: String,
        success: &'static str,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        let read_back = cx.read_from_clipboard().and_then(|item| item.text());
        #[cfg(test)]
        let read_back = match self.mcp.clipboard_readback.clone() {
            Some(forced) => forced,
            None => read_back,
        };
        let strings = copy::mcp_for(self.workspace.locale());
        if clipboard_holds(&text, read_back.as_deref()) {
            self.toast(Tone::Positive, success, detail, cx);
            true
        } else {
            self.toast(Tone::Danger, strings.toast_copy_failed, None, cx);
            false
        }
    }

    /// Navigates directly to Settings -> Workspace -> Local MCP Server while honoring
    /// unsaved Runbook Note and AI Provider editor draft guards (R2, R7).
    pub fn open_mcp_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool == Some(super::shell::Tool::Notes)
            && self
                .notes_panel
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx))
        {
            self.notes_leave_editor(crate::app::notes::LeaveEditor::CloseTool, cx);
            return;
        }
        if self.notes_hold_destination(crate::app::nav::Destination::Settings, cx) {
            return;
        }
        let mcp_index = super::settings::Category::Workspace
            .items()
            .iter()
            .position(|item| *item == super::settings::Item::McpServer)
            .unwrap_or(2);
        if self.workspace.destination() == crate::app::nav::Destination::Settings
            && self.settings_nav.current() != super::settings::Item::McpServer
        {
            self.remember_ai_provider_editor_focus(window, cx);
            self.settings_select_item(super::settings::Category::Workspace, mcp_index, cx);
            if self.settings_nav.current() == super::settings::Item::McpServer {
                self.tool = None;
                self.markdown_selection.clear();
            }
            cx.notify();
            return;
        }
        if self.tool.is_some() {
            if self.tool == Some(super::shell::Tool::Notes) {
                self.notes_panel.editor = None;
                self.notes_panel.reset_transient();
            }
            self.tool = None;
            self.remember_tool_focus_pending = false;
            self.markdown_selection.clear();
        }
        self.select(crate::app::nav::Destination::Settings, window, cx);
        if self.workspace.destination() == crate::app::nav::Destination::Settings {
            self.settings_select_item(super::settings::Category::Workspace, mcp_index, cx);
        }
        cx.notify();
    }

    /// Copies the Streamable HTTP client config when running, or warns when stopped (R2).
    pub fn mcp_copy_active_config_or_warn(&mut self, cx: &mut Context<Self>) {
        if self.mcp.is_running() {
            self.mcp_copy_http_config(cx);
        } else {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.copy_needs_running, None, cx);
            cx.notify();
        }
    }

    /// Copies the loopback endpoint URL (non-secret) to the clipboard.
    pub fn mcp_copy_endpoint_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.mcp.endpoint_url() else {
            return;
        };
        if self.mcp_copy_verified(url.clone(), copy::ux().toast_copied, Some(url), cx) {
            self.mark_copied_feedback("settings.mcp.copy.url", cx);
        }
    }

    /// Copies the Bearer Token to the clipboard WITHOUT echoing the secret into a toast.
    pub fn mcp_copy_token(&mut self, cx: &mut Context<Self>) {
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let strings = copy::mcp_for(self.workspace.locale());
        if self.mcp_copy_verified(
            token.expose().to_owned(),
            strings.toast_token_copied,
            None,
            cx,
        ) {
            self.mark_copied_feedback("settings.mcp.copy.token", cx);
        }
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
        let strings = copy::mcp_for(self.workspace.locale());
        if self.mcp_copy_verified(snippet, strings.toast_http_config_copied, None, cx) {
            self.mark_copied_feedback("settings.mcp.copy.http", cx);
        }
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
        let strings = copy::mcp_for(self.workspace.locale());
        if self.mcp_copy_verified(snippet, strings.toast_stdio_config_copied, None, cx) {
            self.mark_copied_feedback("settings.mcp.copy.stdio", cx);
        }
    }

    // -----------------------------------------------------------------------
    // Non-Blocking Interactive Approval Actions (R8)
    // -----------------------------------------------------------------------

    /// Approves only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// If `request_id` already timed out or was cancelled before the click landed,
    /// surfaces an expiry toast once and prunes cancelled items without touching any
    /// unseen queued approval request. A second press for a request already answered
    /// does nothing and says nothing.
    #[cfg(test)]
    pub(crate) fn mcp_approve_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp_decide(request_id, true, cx);
    }

    /// Rejects only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// Never advances into or mutates an unseen queued approval if `request_id`
    /// already timed out or was cancelled before the click arrived.
    #[cfg(test)]
    pub(crate) fn mcp_deny_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp_decide(request_id, false, cx);
    }

    /// Answers exactly `request_id`, once. Returns whether the answer reached a live
    /// request.
    ///
    /// The ID is remembered whatever happens, so a double press, a stale closure from an
    /// earlier frame, or a press after the request ended is answered by at most one
    /// toast in all; it never moves on to the next queued request.
    fn mcp_decide(&mut self, request_id: Uuid, approve: bool, cx: &mut Context<Self>) -> bool {
        let strings = copy::mcp_for(self.workspace.locale());
        if self.mcp.was_settled(request_id) {
            self.mcp_prune_and_report(cx);
            cx.notify();
            return false;
        }
        let position = self
            .mcp
            .pending_approvals
            .iter()
            .position(|pending| pending.request_id() == request_id);
        self.mcp.remember_settled(request_id);
        let Some(pending) = position.and_then(|pos| self.mcp.pending_approvals.remove(pos)) else {
            self.mcp_prune_and_report(cx);
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            cx.notify();
            return false;
        };
        let delivered = if approve {
            pending.approve()
        } else {
            pending.deny(Some("rejected by user in Shellune window".to_owned()))
        };
        match (delivered, approve) {
            (true, true) => {
                self.toast(Tone::Positive, strings.toast_approved, None, cx);
            }
            (true, false) => {
                self.toast(Tone::Neutral, strings.toast_rejected, None, cx);
            }
            (false, _) => {
                self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            }
        }
        self.mcp_prune_and_report(cx);
        cx.notify();
        delivered
    }

    /// Approves the front-most pending MCP approval without pruning first, so an
    /// expired front item never shifts the action onto an unseen queued request.
    #[cfg(test)]
    pub(crate) fn mcp_approve_current_for_test(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.mcp.pending_approvals.pop_front() else {
            cx.notify();
            return;
        };
        self.mcp.remember_settled(pending.request_id());
        if !pending.approve() {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
        }
        self.mcp_prune_and_report(cx);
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

    /// Seconds left on the front approval and whether they are few enough to warn,
    /// as the banner's countdown shows them.
    fn mcp_front_approval_countdown(&self, cx: &Context<Self>) -> Option<(u64, bool)> {
        #[cfg(feature = "ui-capture")]
        if let Some(left) = self.mcp.capture_approval_seconds_left {
            return Some((left, left <= APPROVAL_URGENT_SECS));
        }
        let request = self.mcp.pending_approvals.front()?.request();
        let left = self.mcp_approval_seconds_left(request.request_id, request.timeout_secs, cx);
        Some((left, left <= APPROVAL_URGENT_SECS))
    }

    /// Unfolds or folds the long content of the front approval.
    fn mcp_toggle_approval_expanded(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp.approval_expanded = if self.mcp.approval_expanded == Some(request_id) {
            None
        } else {
            Some(request_id)
        };
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Keyboard Stops: Visible Focus, Tab Order, Enter/Space (R4, R5)
    // -----------------------------------------------------------------------

    /// The focus handle of one stop. The switch uses the handle a settings search made
    /// for it while there is one, and the port stop is the port field's own handle.
    fn mcp_focus_handle(&self, stop: McpStop, cx: &mut Context<Self>) -> FocusHandle {
        if stop == McpStop::Port {
            return self.mcp.port_field.read(cx).focus_handle().clone();
        }
        if stop == McpStop::Enabled
            && let Some(handle) = self.settings_target_focus("settings.mcp.enabled")
        {
            return handle;
        }
        self.mcp
            .focus
            .get_or_init(|| (0..McpStop::COUNT).map(|_| cx.focus_handle()).collect())[stop.slot()]
        .clone()
    }

    /// Whether the advanced port and token section is drawn unfolded: on request, and
    /// always while something in it needs an answer or reports a problem.
    fn mcp_advanced_shown(&self, cx: &gpui::App) -> bool {
        self.mcp.advanced_open || self.mcp_advanced_held(cx)
    }

    /// Whether something in the advanced section needs an answer or reports a
    /// problem, which holds the section open: the heading then says so and is not a
    /// toggle, since a press could not fold it.
    fn mcp_advanced_held(&self, cx: &gpui::App) -> bool {
        self.mcp.token_rotate_confirm
            || self.mcp.token_warning.is_some()
            || self.mcp_port_field_value(cx).is_none()
    }

    /// The settings page's stops in Tab order, as they are drawn right now; a disabled
    /// control is not a stop. The order is the page's visual order: the switch and the
    /// address's copy button in the head, then the client buttons and previews.
    fn mcp_settings_stops(&self, cx: &gpui::App) -> Vec<McpStop> {
        let mut stops = vec![McpStop::Enabled];
        if self.mcp_running() {
            stops.extend([
                McpStop::CopyUrl,
                McpStop::CopyHttp,
                McpStop::CopyStdio,
                McpStop::PreviewHttp,
                McpStop::PreviewStdio,
            ]);
        }
        if !self.mcp_advanced_held(cx) {
            stops.push(McpStop::Advanced);
        }
        if self.mcp_advanced_shown(cx) {
            stops.push(McpStop::Port);
            if self.mcp_port_apply_enabled(cx) {
                stops.push(McpStop::PortApply);
            }
            stops.push(McpStop::PortAuto);
            if self.mcp.token.is_some() {
                stops.extend([McpStop::TokenReveal, McpStop::TokenCopy]);
            }
            stops.push(McpStop::TokenRotate);
            if self.mcp.token_rotate_confirm {
                stops.extend([McpStop::RotateConfirm, McpStop::RotateCancel]);
            }
        }
        stops
    }

    /// The approval banner's stops in Tab order: unfold (long content only), Reject,
    /// then Approve - the safe answer comes first.
    fn mcp_banner_stops(&self) -> Vec<McpStop> {
        let Some(front) = self.mcp.pending_approvals.front() else {
            return Vec::new();
        };
        let mut stops = Vec::new();
        if approval_content_is_long(front.request().operation.full_content()) {
            stops.push(McpStop::ApprovalExpand);
        }
        stops.extend([McpStop::ApprovalDeny, McpStop::ApprovalApprove]);
        stops
    }

    /// Moves the keyboard from `from` to the next stop (or the previous one with `back`).
    /// The settings page wraps around and Escape leaves it as on every settings page;
    /// past either end of the banner the keyboard goes back to the work it came from.
    fn mcp_step_focus(
        &mut self,
        from: McpStop,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_banner = from.in_banner();
        let stops = if in_banner {
            self.mcp_banner_stops()
        } else {
            self.mcp_settings_stops(cx)
        };
        let len = stops.len();
        let next = match stops.iter().position(|stop| *stop == from) {
            _ if len == 0 => None,
            Some(at) if in_banner => {
                if back {
                    at.checked_sub(1)
                } else {
                    (at + 1 < len).then_some(at + 1)
                }
            }
            Some(at) => Some(if back {
                (at + len - 1) % len
            } else {
                (at + 1) % len
            }),
            None => Some(0),
        };
        match next.map(|index| stops[index]) {
            Some(stop) => {
                let handle = self.mcp_focus_handle(stop, cx);
                window.focus(&handle);
            }
            None => self.mcp_leave_banner(window, cx),
        }
        cx.notify();
    }

    /// The banner stop that holds the keyboard, if one does.
    fn mcp_focused_banner_stop(&self, window: &Window) -> Option<McpStop> {
        let handles = self.mcp.focus.get()?;
        [
            McpStop::ApprovalExpand,
            McpStop::ApprovalDeny,
            McpStop::ApprovalApprove,
        ]
        .into_iter()
        .find(|stop| handles[stop.slot()].is_focused(window))
    }

    /// Gives the banner the keyboard on its safe answer, Reject, and notes which
    /// request the keyboard is looking at. Where the keyboard came from is kept, so
    /// leaving the banner hands it back there.
    fn mcp_focus_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(front) = self.mcp.pending_approvals.front() else {
            return;
        };
        if self.mcp_focused_banner_stop(window).is_none() {
            self.mcp.banner_return = window.focused(cx);
        }
        self.mcp.approval_key_front = Some(front.request_id());
        let deny = self.mcp_focus_handle(McpStop::ApprovalDeny, cx);
        window.focus(&deny);
        cx.notify();
    }

    /// Hands the keyboard back from the banner to the work it came from: the control
    /// that had it before, or the active terminal or page when that is gone or a
    /// dialog has come up since.
    fn mcp_leave_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.approval_key_front = None;
        let back = self.mcp.banner_return.take();
        match back {
            Some(handle) if !self.has_blocking_modal(cx) && self.palette.is_none() => {
                window.focus(&handle);
            }
            _ => self.restore_focus(window, cx),
        }
        cx.notify();
    }

    /// The region step between the work and a waiting approval (F6 or Shift+F6):
    /// from anywhere else it brings the keyboard to the banner's Reject, and from the
    /// banner it hands the keyboard back. It never answers a request. Returns whether
    /// the key was used: only while the banner is on screen and not under a dialog,
    /// so with no request waiting the key reaches the terminal's program unchanged.
    pub(super) fn mcp_region_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mcp.pending_approvals.is_empty()
            || self.palette.is_some()
            || self.has_blocking_modal(cx)
        {
            return false;
        }
        if self.mcp_focused_banner_stop(window).is_some() {
            self.mcp_leave_banner(window, cx);
        } else {
            self.mcp_focus_banner(window, cx);
        }
        true
    }

    /// Keeps the keyboard from being stranded on a banner control that is no longer
    /// drawn. Run before each frame: when the banner went away under the keyboard (a
    /// timeout, a stop or disable, Notes being turned off, a pointer answer) the
    /// keyboard goes back to the work; when the banner now shows a request that has no
    /// such control, it lands on that request's Reject without counting it as read.
    pub(super) fn mcp_settle_banner_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stop) = self.mcp_focused_banner_stop(window) else {
            return;
        };
        if self.mcp_banner_stops().contains(&stop) {
            return;
        }
        if self.mcp.pending_approvals.is_empty() {
            self.mcp_leave_banner(window, cx);
        } else {
            let deny = self.mcp_focus_handle(McpStop::ApprovalDeny, cx);
            window.focus(&deny);
        }
    }

    /// A press on Approve or Reject in the banner.
    ///
    /// From the keyboard, a request that took the front after the keyboard arrived is
    /// never answered by that press, Approve or Reject: the press only moves the
    /// keyboard to Reject so the new request is read first. After an answer the
    /// keyboard stays on the next request's Reject, or goes back to the work when
    /// nothing else waits. The pointer answers the request it was drawn for and leaves
    /// the keyboard alone.
    fn mcp_banner_answer(
        &mut self,
        request_id: Uuid,
        approve: bool,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if by_key && self.mcp.approval_key_front != Some(request_id) {
            self.mcp_focus_banner(window, cx);
            return;
        }
        self.mcp_decide(request_id, approve, cx);
        if by_key {
            if self.mcp.pending_approvals.is_empty() {
                self.mcp_leave_banner(window, cx);
            } else {
                self.mcp_focus_banner(window, cx);
            }
        }
    }

    /// One MCP control as a keyboard stop: a visible focus ring, Enter or Space
    /// presses it once (a held key does not repeat it), Tab and Shift+Tab walk the
    /// stops, and Escape in the banner hands the keyboard back. A pointer press runs
    /// the same action without taking the keyboard from the terminal or field that has
    /// it. `press` learns whether the keyboard pressed it.
    fn mcp_control(
        &self,
        stop: McpStop,
        control: Stateful<Div>,
        press: impl Fn(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.mcp_focus_handle(stop, cx);
        let ring = theme::swatch(palette::FOCUS_RING);
        let press = Rc::new(press);
        let keyed = Rc::clone(&press);
        let in_banner = stop.in_banner();
        control
            .track_focus(&focus)
            .focus(move |style| style.border_2().border_color(ring))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _event, window, _cx| {
                    window.prevent_default();
                    // The banner's own press gives it the keyboard; a press on one of
                    // its buttons only answers.
                    if in_banner {
                        view.mcp.banner_button_down = true;
                    }
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                let modifiers = &keystroke.modifiers;
                let bare = !modifiers.control && !modifiers.alt && !modifiers.platform;
                match keystroke.key.as_str() {
                    "enter" | "space" if bare && !modifiers.shift => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if !event.is_held {
                            keyed(view, true, window, cx);
                        }
                    }
                    "tab" if bare => {
                        cx.stop_propagation();
                        view.mcp_step_focus(stop, modifiers.shift, window, cx);
                    }
                    "escape" if bare && in_banner => {
                        cx.stop_propagation();
                        view.mcp_leave_banner(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                // Enter and Space were answered on key down; their key-up click is not
                // a second press.
                if matches!(event, ClickEvent::Keyboard(_)) {
                    return;
                }
                press(view, false, window, cx);
            }))
    }

    /// Wires Tab in the port field on to the page's next stop, once.
    fn mcp_wire_port_tab(&self, cx: &mut Context<Self>) {
        if self.mcp.port_tab_wired.replace(true) {
            return;
        }
        let view = cx.weak_entity();
        self.mcp.port_field.update(cx, |field, _cx| {
            field.on_tab(move |back, window, app| {
                // The field is still being updated here, and the walk reads it, so the
                // step runs right after this key.
                let view = view.clone();
                window.defer(app, move |window, app| {
                    let _ = view.update(app, |view, cx| {
                        view.mcp_step_focus(McpStop::Port, back, window, cx);
                    });
                });
                true
            });
        });
    }

    /// Non-blocking approval banner drawn above the active destination whenever
    /// an external MCP client requests a write or command-execution tool (R5, R8).
    ///
    /// The first line says what is asked, by whom, the queue position and the time
    /// left; the second names the target. The details scroll between that head and
    /// the decision footer, and the banner takes at most part of the window, so
    /// Reject and Approve stay on screen with the longest content unfolded in the
    /// smallest window. Never draws a blocking scrim and never steals keyboard focus
    /// from the active terminal or form inputs; a press on the banner's surface is
    /// what gives it the keyboard.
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
        let full_content = request.operation.full_content();
        let long_content = approval_content_is_long(full_content);
        let expanded = !long_content || self.mcp.approval_expanded == Some(request_id);
        let shown_content = if expanded {
            full_content.to_owned()
        } else {
            folded_approval_content(full_content)
        };
        let timeout_hint = copy::fill(
            strings.approval_timeout_hint,
            &[("seconds", &request.timeout_secs.to_string())],
        );
        let (seconds_left, urgent) = self
            .mcp_front_approval_countdown(cx)
            .unwrap_or((request.timeout_secs, false));
        let countdown_label = copy::fill(
            strings.approval_seconds_left,
            &[("seconds", &seconds_left.to_string())],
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

        let meta_row =
            |label: &'static str, value: String, selector: &'static str, emphasis: Option<Tone>| {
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
                            .map(|value_el| match emphasis {
                                Some(tone) => value_el
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(tone.text()),
                                None => value_el.text_color(theme::swatch(palette::TEXT_PRIMARY)),
                            })
                            .debug_selector(move || selector.to_owned())
                            .child(SharedString::from(value)),
                    )
            };

        // 1. What is asked, by whom, where it is in the queue and how long is left.
        let countdown_tone = if urgent { Tone::Danger } else { Tone::Neutral };
        let mut head = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .gap_x(metrics.scale(spacing::SNUG))
            .gap_y(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "mcp.approval.head".to_owned())
            .child(icons::icon(op_icon, metrics.icon_size(), tone.text()))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(strings.approval_title)),
            )
            .child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tone.text())
                    .debug_selector(|| "mcp.approval.operation".to_owned())
                    .child(SharedString::from(op_label)),
            )
            .child(meta_row(
                strings.approval_caller,
                caller_label,
                "mcp.approval.caller",
                None,
            ));
        if total > 1 {
            let queue_label = copy::fill(
                strings.approval_queue,
                &[("current", "1"), ("total", &total.to_string())],
            );
            head = head.child(
                components::chip(queue_label, tone, metrics)
                    .debug_selector(|| "mcp.approval.queue".to_owned()),
            );
        }
        head = head.child(
            components::chip(countdown_label, countdown_tone, metrics).debug_selector(move || {
                if urgent {
                    "mcp.approval.countdown.urgent".to_owned()
                } else {
                    "mcp.approval.countdown".to_owned()
                }
            }),
        );

        // 2. The session or note it acts on.
        let mut target = div()
            .flex()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .gap_x(metrics.scale(spacing::BASE))
            .gap_y(metrics.scale(spacing::HAIRLINE))
            .child(meta_row(
                strings.approval_target,
                target_label,
                "mcp.approval.target",
                is_exec.then_some(Tone::Danger),
            ));
        if let Some(tags) = tags_label {
            target = target.child(meta_row(
                strings.approval_tags,
                tags,
                "mcp.approval.tags",
                None,
            ));
        }

        // 3. The exact content, folded when long, scrolling in its own box.
        let mut content_head = div()
            .debug_selector(move || {
                if !long_content {
                    "mcp.approval.content.head".to_owned()
                } else if expanded {
                    "mcp.approval.content.expanded".to_owned()
                } else {
                    "mcp.approval.content.folded".to_owned()
                }
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.approval_content)),
            );
        if long_content {
            let toggle_label = if expanded {
                strings.approval_collapse
            } else {
                strings.approval_expand
            };
            content_head = content_head.child(
                self.mcp_control(
                    McpStop::ApprovalExpand,
                    components::compact_button(toggle_label, Variant::Ghost, metrics)
                        .id(SharedString::from(format!(
                            "mcp.approval.expand.{request_id}"
                        )))
                        .debug_selector(|| "mcp.approval.expand".to_owned()),
                    move |view, _by_key, _window, cx| {
                        view.mcp_toggle_approval_expanded(request_id, cx);
                    },
                    cx,
                ),
            );
        }
        let content_box = div()
            .id("mcp.approval.content")
            .debug_selector(|| "mcp.approval.content".to_owned())
            .track_scroll(&self.mcp.approval_scroll)
            .w_full()
            .flex_none()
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
            .child(SharedString::from(shown_content));
        let body = div()
            .id("mcp.approval.body")
            .debug_selector(|| "mcp.approval.body".to_owned())
            .track_scroll(&self.mcp.approval_body_scroll)
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(target)
            .child(content_head)
            .child(content_box);

        // 4. The decision, outside the scrolling part so it is always reachable.
        let deny_id = SharedString::from(format!("mcp.approval.deny.{request_id}"));
        let approve_id = SharedString::from(format!("mcp.approval.approve.{request_id}"));
        let footer = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "mcp.approval.footer".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(MCP_APPROVAL_HINT_MIN_WIDTH))
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(timeout_hint))
                    .child(
                        div()
                            .debug_selector(|| "mcp.approval.keyboard_hint".to_owned())
                            .child(SharedString::from(strings.approval_keyboard_hint)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        self.mcp_control(
                            McpStop::ApprovalDeny,
                            components::compact_button(
                                strings.approval_deny,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(deny_id)
                            .debug_selector(|| "mcp.approval.deny".to_owned()),
                            move |view, by_key, window, cx| {
                                view.mcp_banner_answer(request_id, false, by_key, window, cx);
                            },
                            cx,
                        ),
                    )
                    .child(
                        self.mcp_control(
                            McpStop::ApprovalApprove,
                            components::compact_button(approve_label, approve_variant, metrics)
                                .id(approve_id)
                                .debug_selector(|| "mcp.approval.approve".to_owned()),
                            move |view, by_key, window, cx| {
                                view.mcp_banner_answer(request_id, true, by_key, window, cx);
                            },
                            cx,
                        ),
                    ),
            );

        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .flex_none()
                .max_h(relative(MCP_APPROVAL_MAX_SHARE))
                .overflow_hidden()
                .bg(tone.chip_background())
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::SNUG))
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "mcp.approval.banner".to_owned())
                // Pressing the banner itself, not one of its buttons, is the explicit
                // way to give it the keyboard; it lands on Reject.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _event, window, cx| {
                        if std::mem::take(&mut view.mcp.banner_button_down) {
                            return;
                        }
                        view.mcp_focus_banner(window, cx);
                        // A focusable ancestor would otherwise take the keyboard back on
                        // this same press.
                        window.prevent_default();
                    }),
                )
                .child(head)
                .child(body)
                .child(footer),
        )
    }

    // -----------------------------------------------------------------------
    // MCP Settings Page (R1, R7, R11)
    // -----------------------------------------------------------------------

    /// What the port field holds: the port it parses to (an empty field means `0`,
    /// automatic), or `None` when it is not a port at all.
    fn mcp_port_field_value(&self, cx: &gpui::App) -> Option<u16> {
        let raw = self.mcp.port_field.read(cx).text().trim().to_owned();
        if raw.is_empty() {
            Some(0)
        } else {
            raw.parse::<u16>().ok()
        }
    }

    /// Marks the port field invalid the moment it stops holding a port; called whenever
    /// the field changes.
    pub(super) fn mcp_port_field_changed(&mut self, cx: &mut Context<Self>) {
        let invalid = self.mcp_port_field_value(cx).is_none();
        self.mcp
            .port_field
            .update(cx, |field, cx| field.set_invalid(invalid, cx));
        cx.notify();
    }

    /// Whether "Apply port" can be pressed: the field holds a port that differs from
    /// the saved one.
    fn mcp_port_apply_enabled(&self, cx: &gpui::App) -> bool {
        self.mcp_port_field_value(cx)
            .is_some_and(|port| port != self.mcp.settings.port)
    }

    /// Opens the inline question before the token is rotated.
    pub fn mcp_request_token_rotation(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = true;
        cx.notify();
    }

    /// Closes the inline rotation question without touching the token.
    pub fn mcp_cancel_token_rotation(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = false;
        cx.notify();
    }

    /// A client config snippet as the settings page previews it: the live endpoint
    /// with the token masked, never the real token.
    fn mcp_config_preview(&self, stdio: bool) -> Option<String> {
        let endpoint = self.mcp.endpoint_url()?;
        let masked = self
            .mcp
            .token
            .as_ref()
            .map_or_else(|| "••••••••".to_owned(), masked_token_preview);
        Some(if stdio {
            stdio_client_config_json(&current_binary_path(), &endpoint, &masked)
        } else {
            streamable_http_client_config_json(&endpoint, &masked)
        })
    }

    /// One inline notice in the settings card.
    fn mcp_notice(
        tone: Tone,
        text: String,
        selector: &'static str,
        metrics: theme::Metrics,
    ) -> Div {
        components::banner(tone, metrics)
            .debug_selector(move || selector.to_owned())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(text)),
            )
    }

    /// Settings page for the device-local loopback MCP Server (R1, R4, R7, R11).
    ///
    /// The page follows the task: the state and its switch first, then what a client
    /// needs to connect, then the advanced port and token (folded), then the tools a
    /// client gets, grouped by whether they ask first.
    pub(super) fn settings_mcp_server_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        self.mcp_wire_port_tab(cx);

        let running = self.mcp_running();
        let has_error = self.mcp.read_problem.is_some() || self.mcp.status_error.is_some();

        let mut card = components::card(metrics)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .pb(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.card.mcp-server".to_owned());

        card = card.child(self.mcp_status_section(running, has_error, cx));

        // Start and settings failures sit right under the state they explain.
        let notices = [
            self.mcp.read_problem.as_ref().map(|problem| {
                (
                    Tone::Danger,
                    copy::fill(strings.error_read_problem, &[("reason", problem)]),
                    "settings.mcp.read_problem",
                )
            }),
            self.mcp
                .status_error
                .clone()
                .map(|err| (Tone::Danger, err, "settings.mcp.error")),
        ];
        for (tone, text, selector) in notices.into_iter().flatten() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .child(Self::mcp_notice(tone, text, selector, metrics)),
            );
        }

        card = card.child(self.mcp_client_section(running, cx));
        card = card.child(self.mcp_advanced_section(cx));
        card.child(self.mcp_tools_section(cx))
    }

    /// The first part of the page: the state, its switch and, while running, the
    /// address and its copy button.
    fn mcp_status_section(&self, running: bool, has_error: bool, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let ux = copy::ux();
        let metrics = self.metrics();
        let (status_tone, status_label) = if running {
            (Tone::Positive, strings.status_running)
        } else if has_error {
            (Tone::Danger, strings.status_error)
        } else {
            (Tone::Neutral, strings.status_stopped)
        };
        let enabled = self.mcp_enabled();
        let switch = self.mcp_control(
            McpStop::Enabled,
            components::labelled_switch(
                enabled,
                if enabled { ux.notice_on } else { ux.notice_off },
                "settings.mcp.enabled",
                metrics,
            )
            .id("settings.mcp.enabled")
            .debug_selector(|| "settings.mcp.enabled".to_owned()),
            move |view, _by_key, _window, cx| view.set_mcp_enabled(!enabled, cx),
            cx,
        );
        let state_line = div()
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
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "settings.mcp.status".to_owned())
                    .child(components::status_dot(status_tone, metrics))
                    // The word keeps its own width: in a wrapping row a shrinkable
                    // label is laid out at nothing and broken into one letter a line.
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .debug_selector(|| "settings.mcp.status.label".to_owned())
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(status_label)),
                    ),
            )
            .child(switch);
        let endpoint_line = match self.mcp_endpoint_url() {
            Some(url) => div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.mcp.endpoint".to_owned())
                        .child(SharedString::from(url)),
                )
                .child({
                    let copied = self.is_copied_feedback("settings.mcp.copy.url");
                    let button = if copied {
                        components::compact_button("", Variant::Ghost, metrics)
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::POSITIVE))
                            .child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::POSITIVE),
                            ))
                            .child(copy::shared_for(self.workspace.locale()).copied_short)
                    } else {
                        components::compact_button(strings.copy_url, Variant::Ghost, metrics)
                    };
                    self.mcp_control(
                        McpStop::CopyUrl,
                        button
                            .id("settings.mcp.copy.url")
                            .debug_selector(|| "settings.mcp.copy.url".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_copy_endpoint_url(cx),
                        cx,
                    )
                    .flex_none()
                }),
            None => div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.mcp.endpoint".to_owned())
                .child(SharedString::from(strings.endpoint_stopped)),
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .px(metrics.scale(spacing::BASE))
            .pt(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.mcp.header".to_owned())
            .child(state_line)
            .child(endpoint_line)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.module_hint)),
            )
    }

    /// The second part of the page, what a client needs: the copy buttons (HTTP
    /// first, as the main action while running) and the masked previews. Stopped,
    /// both are unavailable and say why.
    fn mcp_client_section(&self, running: bool, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let copy_button = |view: &Self,
                           stop: McpStop,
                           label: &'static str,
                           variant: Variant,
                           selector: &'static str,
                           stdio: bool,
                           cx: &mut Context<Self>| {
            if running {
                let copied = view.is_copied_feedback(selector);
                let button = if copied {
                    let check_color = if variant == Variant::Primary {
                        theme::swatch(palette::ON_ACCENT)
                    } else {
                        theme::swatch(palette::POSITIVE)
                    };
                    components::compact_button("", variant, metrics)
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .text_color(check_color)
                        .child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            check_color,
                        ))
                        .child(copy::shared_for(view.workspace.locale()).copied_short)
                } else {
                    components::compact_button(label, variant, metrics)
                };
                view.mcp_control(
                    stop,
                    button
                        .id(selector)
                        .debug_selector(move || selector.to_owned()),
                    move |view, _by_key, _window, cx| {
                        if stdio {
                            view.mcp_copy_stdio_config(cx);
                        } else {
                            view.mcp_copy_http_config(cx);
                        }
                    },
                    cx,
                )
            } else {
                components::compact_button_with_state(
                    label,
                    variant,
                    ControlState::Disabled,
                    metrics,
                )
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .tooltip(components::tooltip(strings.copy_needs_running))
            }
        };
        let http = copy_button(
            self,
            McpStop::CopyHttp,
            strings.copy_http_config,
            Variant::Primary,
            "settings.mcp.copy.http",
            false,
            cx,
        );
        let stdio = copy_button(
            self,
            McpStop::CopyStdio,
            strings.copy_stdio_config,
            Variant::Secondary,
            "settings.mcp.copy.stdio",
            true,
            cx,
        );
        let mut section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .debug_selector(|| "settings.mcp.client".to_owned())
            .child(components::section_label(
                strings.client_config_label,
                metrics,
            ))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.client_config_hint)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(http)
                    .child(stdio),
            );
        if !running {
            return section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "settings.mcp.copy.reason".to_owned())
                    .child(SharedString::from(strings.copy_needs_running)),
            );
        }
        for stdio in [false, true] {
            let (open, title, head_id, body_id, stop) = if stdio {
                (
                    self.mcp.stdio_preview_open,
                    strings.preview_stdio_title,
                    "settings.mcp.preview.stdio",
                    "settings.mcp.preview.stdio.body",
                    McpStop::PreviewStdio,
                )
            } else {
                (
                    self.mcp.http_preview_open,
                    strings.preview_http_title,
                    "settings.mcp.preview.http",
                    "settings.mcp.preview.http.body",
                    McpStop::PreviewHttp,
                )
            };
            section = section.child(
                self.mcp_control(
                    stop,
                    components::disclosure(open, title, strings.preview_hint, metrics)
                        .id(head_id)
                        .debug_selector(move || head_id.to_owned()),
                    move |view, _by_key, _window, cx| {
                        if stdio {
                            view.mcp.stdio_preview_open = !view.mcp.stdio_preview_open;
                        } else {
                            view.mcp.http_preview_open = !view.mcp.http_preview_open;
                        }
                        cx.notify();
                    },
                    cx,
                ),
            );
            if open && let Some(body) = self.mcp_config_preview(stdio) {
                section = section.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .rounded(metrics.scale(radius::SMALL))
                        .bg(theme::swatch(palette::SURFACE))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .p(metrics.scale(spacing::TIGHT))
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(move || body_id.to_owned())
                        .child(SharedString::from(body)),
                );
            }
        }
        section
    }

    /// The third part of the page, the port and the token, folded under one
    /// disclosure. It opens by itself while the port field is invalid, a rotation waits
    /// for an answer or the token could not be saved, so a problem there is never
    /// hidden.
    fn mcp_advanced_section(&self, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let shown = self.mcp_advanced_shown(cx);
        // Held open, the heading is not a toggle: a press could not fold it, so it
        // says why it stays open instead of drawing a chevron that does nothing.
        let heading = if self.mcp_advanced_held(cx) {
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "settings.mcp.advanced".to_owned())
                .child(components::section_label(strings.advanced_label, metrics))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.mcp.advanced.held".to_owned())
                        .child(SharedString::from(strings.advanced_held_open)),
                )
        } else {
            div().w_full().min_w_0().child(
                self.mcp_control(
                    McpStop::Advanced,
                    components::disclosure(
                        shown,
                        strings.advanced_label,
                        strings.advanced_hint,
                        metrics,
                    )
                    .id("settings.mcp.advanced")
                    .debug_selector(|| "settings.mcp.advanced".to_owned()),
                    move |view, _by_key, _window, cx| {
                        view.mcp.advanced_open = !shown;
                        cx.notify();
                    },
                    cx,
                ),
            )
        };
        let mut section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.mcp.advanced.section".to_owned())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .child(heading),
            );
        if !shown {
            return section;
        }

        // Loopback port input + Apply (only for a valid, changed port) + Auto (0).
        let port_valid = self.mcp_port_field_value(cx).is_some();
        let apply_enabled = self.mcp_port_apply_enabled(cx);
        let apply_button = if apply_enabled {
            self.mcp_control(
                McpStop::PortApply,
                components::compact_button(strings.port_apply, Variant::Secondary, metrics)
                    .id("settings.mcp.port.apply")
                    .debug_selector(|| "settings.mcp.port.apply".to_owned()),
                |view, _by_key, _window, cx| view.mcp_apply_port(cx),
                cx,
            )
        } else {
            components::compact_button_with_state(
                strings.port_apply,
                Variant::Secondary,
                ControlState::Disabled,
                metrics,
            )
            .id("settings.mcp.port.apply")
            .debug_selector(|| "settings.mcp.port.apply.disabled".to_owned())
        };
        let port_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .min_w_0()
            .child(
                div()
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
                    .child(apply_button)
                    .child(
                        self.mcp_control(
                            McpStop::PortAuto,
                            components::compact_button(
                                strings.port_auto,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("settings.mcp.port.auto")
                            .debug_selector(|| "settings.mcp.port.auto".to_owned()),
                            |view, _by_key, _window, cx| view.mcp_use_auto_port(cx),
                            cx,
                        ),
                    ),
            )
            .when(!port_valid, |control| {
                control.child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .debug_selector(|| "settings.mcp.port.invalid".to_owned())
                        .child(SharedString::from(strings.port_invalid)),
                )
            });
        section = section.child(self.settings_row(
            "mcp-port",
            strings.port_label,
            strings.port_hint,
            port_control,
        ));

        // Bearer Token (masked by default) + Show/Hide + Copy + Rotate (confirmed inline).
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
        let mut token_buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if has_token {
            token_buttons = token_buttons
                .child(
                    self.mcp_control(
                        McpStop::TokenReveal,
                        components::compact_button(reveal_label, Variant::Secondary, metrics)
                            .id("settings.mcp.token.reveal")
                            .debug_selector(|| "settings.mcp.token.reveal".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_toggle_token_reveal(cx),
                        cx,
                    ),
                )
                .child({
                    let copied = self.is_copied_feedback("settings.mcp.copy.token");
                    let button = if copied {
                        components::compact_button("", Variant::Secondary, metrics)
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::POSITIVE))
                            .child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::POSITIVE),
                            ))
                            .child(copy::shared_for(self.workspace.locale()).copied_short)
                    } else {
                        components::compact_button(strings.token_copy, Variant::Secondary, metrics)
                    };
                    self.mcp_control(
                        McpStop::TokenCopy,
                        button
                            .id("settings.mcp.copy.token")
                            .debug_selector(|| "settings.mcp.copy.token".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_copy_token(cx),
                        cx,
                    )
                });
        }
        token_buttons = token_buttons.child(
            self.mcp_control(
                McpStop::TokenRotate,
                components::compact_button(strings.token_rotate, Variant::Secondary, metrics)
                    .id("settings.mcp.token.rotate")
                    .debug_selector(|| "settings.mcp.token.rotate".to_owned()),
                |view, _by_key, _window, cx| view.mcp_request_token_rotation(cx),
                cx,
            ),
        );
        let token_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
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
            .child(token_buttons);
        section = section.child(self.settings_row(
            "mcp-token",
            strings.token_label,
            strings.token_hint,
            token_control,
        ));
        if let Some(warning) = self.mcp.token_warning.clone() {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .child(Self::mcp_notice(
                        Tone::Warning,
                        warning,
                        "settings.mcp.token_warning",
                        metrics,
                    )),
            );
        }
        if self.mcp.token_rotate_confirm {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "settings.mcp.token.rotate.prompt".to_owned())
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(strings.token_rotate_prompt)),
                            )
                            .child(
                                self.mcp_control(
                                    McpStop::RotateConfirm,
                                    components::compact_button(
                                        strings.token_rotate_confirm,
                                        Variant::Danger,
                                        metrics,
                                    )
                                    .id("settings.mcp.token.rotate.confirm")
                                    .debug_selector(|| {
                                        "settings.mcp.token.rotate.confirm".to_owned()
                                    }),
                                    |view, _by_key, _window, cx| view.mcp_rotate_token(cx),
                                    cx,
                                ),
                            )
                            .child(
                                self.mcp_control(
                                    McpStop::RotateCancel,
                                    components::compact_button(
                                        strings.cancel,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .id("settings.mcp.token.rotate.cancel")
                                    .debug_selector(|| {
                                        "settings.mcp.token.rotate.cancel".to_owned()
                                    }),
                                    |view, _by_key, _window, cx| view.mcp_cancel_token_rotation(cx),
                                    cx,
                                ),
                            ),
                    ),
            );
        }
        section
    }

    /// The last part of the page, the tools a client gets: those it may call directly
    /// apart from those that ask in this window first. The list scrolls inside a
    /// bounded box, so a long list never pushes the page's own controls away.
    fn mcp_tools_section(&self, _cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let tool_row = |name: &'static str, gated: bool| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .debug_selector(move || format!("settings.mcp.tool.{name}"))
                .child(
                    div()
                        .flex_none()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(mcp_tool_description(strings, name))),
                )
                .when(gated, |row| {
                    row.child(
                        components::chip(strings.tool_needs_approval, Tone::Warning, metrics)
                            .debug_selector(move || format!("settings.mcp.tool.{name}.approval")),
                    )
                })
        };
        let group_label = |label: &'static str, selector: &'static str| {
            div()
                .pt(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(move || selector.to_owned())
                .child(SharedString::from(label))
        };
        let mut list = div()
            .id("settings.mcp.tools.list")
            .debug_selector(|| "settings.mcp.tools.list".to_owned())
            .track_scroll(&self.mcp.tools_scroll)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(MCP_TOOLS_MAX_HEIGHT))
            .overflow_y_scroll()
            .child(group_label(
                strings.tools_direct_label,
                "settings.mcp.tools.direct",
            ));
        for &name in EXPOSED_TOOL_NAMES {
            if !APPROVAL_GATED_TOOL_NAMES.contains(&name) {
                list = list.child(tool_row(name, false));
            }
        }
        list = list.child(group_label(
            strings.tools_gated_label,
            "settings.mcp.tools.gated",
        ));
        for &name in EXPOSED_TOOL_NAMES {
            if APPROVAL_GATED_TOOL_NAMES.contains(&name) {
                list = list.child(tool_row(name, true));
            }
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .px(metrics.scale(spacing::BASE))
            .debug_selector(|| "settings.mcp.tools".to_owned())
            .child(components::section_label(strings.tools_label, metrics))
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.tools_hint)),
            )
            .child(list)
    }

    // -----------------------------------------------------------------------
    // Test Seams
    // -----------------------------------------------------------------------

    /// Shows the stopped MCP configuration with fixture-only token metadata and the
    /// advanced port and token section unfolded, so the shot shows those controls.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_settings(&mut self, error: bool, cx: &mut Context<Self>) {
        self.capture_settings_page(crate::app::view::settings::Item::McpServer, cx);
        self.settings_reveal_item(
            crate::app::view::settings::Category::Workspace,
            crate::app::view::settings::Item::McpServer,
        );
        self.mcp.token = Some(SecretString::new("capture-token-not-a-credential"));
        self.mcp.http_preview_open = true;
        self.mcp.advanced_open = true;
        self.mcp.status_error = error.then(|| {
            "fixture: the requested loopback port is already in use; no listener was started"
                .to_owned()
        });
        cx.notify();
    }

    /// Installs one already-constructed approval without an MCP client or listener.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_approval(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let prune_after = self
            .mcp
            .approval_timeout
            .saturating_add(APPROVAL_PRUNE_GRACE);
        let request_id = pending.request_id();
        self.mcp_enqueue_approval(pending, prune_after, cx);
        if expanded {
            self.mcp.approval_expanded = Some(request_id);
        }
        self.mcp.approval_ticker = None;
        self.mcp.capture_approval_seconds_left = Some(90);
        cx.notify();
    }

    /// Whether a static MCP settings or approval fixture has arrived.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_ready(&self, approval: bool, error: bool) -> Result<(), String> {
        if self.mcp_running() {
            return Err("the static MCP fixture unexpectedly opened a listener".to_owned());
        }
        if approval {
            if self.mcp.pending_approvals.len() != 1 {
                return Err("the MCP approval fixture is not waiting exactly once".to_owned());
            }
            if self.mcp.capture_approval_seconds_left != Some(90) {
                return Err("the MCP approval countdown is not frozen".to_owned());
            }
            if let Some(front) = self.mcp.pending_approvals.front()
                && approval_content_is_long(front.request().operation.full_content())
                && self.mcp.approval_expanded != Some(front.request_id())
            {
                return Err("the long MCP approval is not unfolded".to_owned());
            }
            return Ok(());
        }
        if self.settings_page_id() != ("workspace", "mcp-server") {
            return Err("the MCP settings page is not open".to_owned());
        }
        self.capture_settings_item_visible(crate::app::view::settings::Item::McpServer)?;
        if self.mcp.status_error.is_some() != error {
            return Err("the MCP settings error does not match the fixture".to_owned());
        }
        if !self.mcp.advanced_open {
            return Err("the MCP advanced section is not unfolded".to_owned());
        }
        Ok(())
    }

    /// Queues `pending` exactly as the approval task does when the server sends one.
    #[cfg(test)]
    pub(crate) fn mcp_push_approval_for_test(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        cx: &mut Context<Self>,
    ) {
        let prune_after = self
            .mcp
            .approval_timeout
            .saturating_add(APPROVAL_PRUNE_GRACE);
        self.mcp_enqueue_approval(pending, prune_after, cx);
    }

    /// Gives the keyboard to one MCP stop the way a walk into it would; for the banner
    /// this is the explicit press on its surface.
    #[cfg(test)]
    pub(crate) fn mcp_focus_stop_for_test(
        &mut self,
        stop: McpStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if stop.in_banner() {
            self.mcp.approval_key_front = self
                .mcp
                .pending_approvals
                .front()
                .map(shellune_mcp::PendingApproval::request_id);
        }
        let handle = self.mcp_focus_handle(stop, cx);
        window.focus(&handle);
        cx.notify();
    }

    /// The MCP stop that holds the keyboard, if any.
    #[cfg(test)]
    pub(crate) fn mcp_focused_stop_for_test(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<McpStop> {
        [
            McpStop::Enabled,
            McpStop::CopyHttp,
            McpStop::CopyStdio,
            McpStop::CopyUrl,
            McpStop::PreviewHttp,
            McpStop::PreviewStdio,
            McpStop::Advanced,
            McpStop::Port,
            McpStop::PortApply,
            McpStop::PortAuto,
            McpStop::TokenReveal,
            McpStop::TokenCopy,
            McpStop::TokenRotate,
            McpStop::RotateConfirm,
            McpStop::RotateCancel,
            McpStop::ApprovalExpand,
            McpStop::ApprovalDeny,
            McpStop::ApprovalApprove,
        ]
        .into_iter()
        .find(|stop| self.mcp_focus_handle(*stop, cx).is_focused(window))
    }

    /// Makes the next copies read back `readback` instead of what the clipboard holds
    /// (`None` restores the real read-back).
    #[cfg(test)]
    pub(crate) fn mcp_force_clipboard_readback_for_test(
        &mut self,
        readback: Option<Option<String>>,
    ) {
        self.mcp.clipboard_readback = readback;
    }

    /// Whether the advanced port and token section is drawn unfolded.
    #[cfg(test)]
    pub(crate) fn mcp_advanced_shown_for_test(&self, cx: &gpui::App) -> bool {
        self.mcp_advanced_shown(cx)
    }

    /// How many toasts this window has shown since it opened, expired ones included.
    #[cfg(test)]
    pub(crate) fn mcp_toasts_shown_for_test(&self) -> u64 {
        self.next_toast
    }

    /// Whether the clipboard read-back `read_back` counts as holding `expected`.
    #[cfg(test)]
    pub(crate) fn mcp_clipboard_holds_for_test(expected: &str, read_back: Option<&str>) -> bool {
        clipboard_holds(expected, read_back)
    }

    /// Seconds the banner's countdown shows for the front approval, and whether it warns.
    #[cfg(test)]
    pub(crate) fn mcp_front_approval_countdown_for_test(
        &self,
        cx: &Context<Self>,
    ) -> Option<(u64, bool)> {
        self.mcp_front_approval_countdown(cx)
    }

    /// Whether the inline token-rotation question is open.
    #[cfg(test)]
    pub(crate) fn mcp_token_rotate_confirm_for_test(&self) -> bool {
        self.mcp.token_rotate_confirm
    }

    /// Whether the port field holds a port, and whether "Apply port" can be pressed.
    #[cfg(test)]
    pub(crate) fn mcp_port_input_for_test(&self, cx: &gpui::App) -> (bool, bool) {
        (
            self.mcp_port_field_value(cx).is_some(),
            self.mcp_port_apply_enabled(cx),
        )
    }

    /// Whether the front approval shows its whole content: short content always does,
    /// long content only once unfolded.
    #[cfg(test)]
    pub(crate) fn mcp_front_approval_expanded_for_test(&self) -> Option<bool> {
        let request = self.mcp.pending_approvals.front()?.request();
        Some(
            !approval_content_is_long(request.operation.full_content())
                || self.mcp.approval_expanded == Some(request.request_id),
        )
    }

    /// The masked config preview the settings page would show.
    #[cfg(test)]
    pub(crate) fn mcp_config_preview_for_test(&self, stdio: bool) -> Option<String> {
        self.mcp_config_preview(stdio)
    }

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
