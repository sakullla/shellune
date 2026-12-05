//! Device-local MCP Server controller state and GPUI `McpBackend` async bridge
//! (R1, R7, R8, R10, R11).
//!
//! This module owns the non-rendering lifecycle of Shellune's local loopback
//! MCP Server:
//! * device-local `mcp.json` persistence (`enabled` defaults to `false`,
//!   `port` defaults to `0` for automatic loopback port selection);
//! * executor-agnostic request queue bridging the Tokio `McpServerHandle` to
//!   GPUI's main thread without blocking either runtime;
//! * non-blocking queue of live [`PendingApproval`] prompts awaiting human
//!   decision in the Shellune window;
//! * deterministic teardown on disable or controller drop so the `127.0.0.1`
//!   port is released and pending approvals are cancelled immediately.

use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use gpui::{Entity, FocusHandle, ScrollHandle};
use shellune_core::SecretString;
use shellune_mcp::{
    AppendNoteResult, BoxFuture, CreateNoteInput, DEFAULT_APPROVAL_TIMEOUT, ExecuteCommandResult,
    InsertTerminalResult, McpAuditEvent, McpBackend, McpBackendError, McpClientPreset,
    McpCommandBlocksResponse, McpHostSummary, McpNoteDetail, McpNoteSearchResponse,
    McpServerHandle, McpSessionSummary, PendingApproval, SearchNotesQuery,
};
use shellune_storage::{McpSettings, McpSettingsStore};
use shellune_terminal::BoundedTerminalText;
use uuid::Uuid;

use crate::app::text_field::TextField;

/// Executor-agnostic async MPSC queue backed by `std::sync::Mutex` and
/// `futures_channel::oneshot`.
///
/// Tokio worker threads push [`McpBackendCall`] values without needing any GPUI
/// handle, and a single `cx.spawn` task on the GPUI executor awaits them with
/// zero polling.
pub struct McpAsyncQueue<T> {
    state: Mutex<QueueState<T>>,
}

struct QueueState<T> {
    items: VecDeque<T>,
    closed: bool,
    waiter: Option<oneshot::Sender<()>>,
}

impl<T> McpAsyncQueue<T> {
    /// Creates an open, empty queue.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                closed: false,
                waiter: None,
            }),
        })
    }

    /// Enqueues an item and wakes any awaiting consumer. Returns `false` if the
    /// queue has already been closed.
    pub fn push(&self, item: T) -> bool {
        let waiter = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return false;
            }
            state.items.push_back(item);
            state.waiter.take()
        };
        if let Some(tx) = waiter {
            let _ = tx.send(());
        }
        true
    }

    /// Marks the queue closed, drops any unserved items (automatically cancelling
    /// their oneshot responders), and wakes the consumer.
    pub fn close(&self) {
        let waiter = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closed = true;
            state.items.clear();
            state.waiter.take()
        };
        if let Some(tx) = waiter {
            let _ = tx.send(());
        }
    }

    /// Awaits the next queued item, returning `None` once the queue is closed.
    pub async fn next(&self) -> Option<T> {
        loop {
            let rx = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(item) = state.items.pop_front() {
                    return Some(item);
                }
                if state.closed {
                    return None;
                }
                let (tx, rx) = oneshot::channel();
                state.waiter = Some(tx);
                rx
            };
            let _ = rx.await;
        }
    }
}

/// One backend RPC dispatched from the Tokio MCP server onto the GPUI window.
pub enum McpBackendCall {
    ListHosts {
        query: Option<String>,
        group: Option<String>,
        reply: oneshot::Sender<Result<Vec<McpHostSummary>, McpBackendError>>,
    },
    ListSessions {
        reply: oneshot::Sender<Result<Vec<McpSessionSummary>, McpBackendError>>,
    },
    ReadTerminalOutput {
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
        reply: oneshot::Sender<Result<BoundedTerminalText, McpBackendError>>,
    },
    ReadCommandBlocks {
        session_id: String,
        limit: usize,
        max_output_bytes: usize,
        reply: oneshot::Sender<Result<McpCommandBlocksResponse, McpBackendError>>,
    },
    SearchNotes {
        query: SearchNotesQuery,
        reply: oneshot::Sender<Result<McpNoteSearchResponse, McpBackendError>>,
    },
    GetNote {
        note_id: String,
        reply: oneshot::Sender<Result<McpNoteDetail, McpBackendError>>,
    },
    PreflightTerminalSession {
        session_id: String,
        reply: oneshot::Sender<Result<String, McpBackendError>>,
    },
    PreflightNotesEnabled {
        reply: oneshot::Sender<Result<(), McpBackendError>>,
    },
    PreflightAppendNote {
        note_id: String,
        reply: oneshot::Sender<Result<String, McpBackendError>>,
    },
    InsertTerminalText {
        session_id: String,
        text: String,
        reply: oneshot::Sender<Result<InsertTerminalResult, McpBackendError>>,
    },
    ExecuteTerminalCommand {
        session_id: String,
        command: String,
        reply: oneshot::Sender<Result<ExecuteCommandResult, McpBackendError>>,
    },
    CreateNote {
        input: CreateNoteInput,
        reply: oneshot::Sender<Result<McpNoteDetail, McpBackendError>>,
    },
    AppendNote {
        note_id: String,
        addition: String,
        reply: oneshot::Sender<Result<AppendNoteResult, McpBackendError>>,
    },
}

/// [`McpBackend`] implementation that forwards every tool request across
/// [`McpAsyncQueue`] to the live `ShelluneView` on the GPUI main thread.
///
/// Structurally mirrors [`McpBackend`]: exposes zero auto-connect, SFTP file
/// mutation, or Vault/credential read operations (R10).
pub struct GpuiMcpBackend {
    queue: Arc<McpAsyncQueue<McpBackendCall>>,
}

impl GpuiMcpBackend {
    /// Creates a new backend bound to `queue`.
    #[must_use]
    pub fn new(queue: Arc<McpAsyncQueue<McpBackendCall>>) -> Self {
        Self { queue }
    }

    async fn call<T>(
        queue: Arc<McpAsyncQueue<McpBackendCall>>,
        build: impl FnOnce(oneshot::Sender<Result<T, McpBackendError>>) -> McpBackendCall,
    ) -> Result<T, McpBackendError> {
        let (reply, rx) = oneshot::channel();
        if !queue.push(build(reply)) {
            return Err(McpBackendError::Internal {
                reason: "Shellune MCP backend is stopped".to_owned(),
            });
        }
        rx.await.unwrap_or_else(|_| {
            Err(McpBackendError::Internal {
                reason: "Shellune window closed before answering the MCP request".to_owned(),
            })
        })
    }
}

impl McpBackend for GpuiMcpBackend {
    fn list_hosts(
        &self,
        query: Option<String>,
        group: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<McpHostSummary>, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::ListHosts {
            query,
            group,
            reply,
        }))
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<McpSessionSummary>, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::ListSessions {
            reply,
        }))
    }

    fn read_terminal_output(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<BoundedTerminalText, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ReadTerminalOutput {
                session_id,
                max_lines,
                max_bytes,
                reply,
            }
        }))
    }

    fn read_command_blocks(
        &self,
        session_id: String,
        limit: usize,
        max_output_bytes: usize,
    ) -> BoxFuture<'_, Result<McpCommandBlocksResponse, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ReadCommandBlocks {
                session_id,
                limit,
                max_output_bytes,
                reply,
            }
        }))
    }

    fn search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> BoxFuture<'_, Result<McpNoteSearchResponse, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::SearchNotes {
            query,
            reply,
        }))
    }

    fn get_note(&self, note_id: String) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::GetNote {
            note_id,
            reply,
        }))
    }

    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightTerminalSession { session_id, reply }
        }))
    }

    fn preflight_notes_enabled(&self) -> BoxFuture<'_, Result<(), McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightNotesEnabled { reply }
        }))
    }

    fn preflight_append_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightAppendNote { note_id, reply }
        }))
    }

    fn insert_terminal_text(
        &self,
        session_id: String,
        text: String,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::InsertTerminalText {
                session_id,
                text,
                reply,
            }
        }))
    }

    fn execute_terminal_command(
        &self,
        session_id: String,
        command: String,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::ExecuteTerminalCommand {
                session_id,
                command,
                reply,
            }
        }))
    }

    fn create_note(
        &self,
        input: CreateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::CreateNote {
            input,
            reply,
        }))
    }

    fn append_note(
        &self,
        note_id: String,
        addition: String,
    ) -> BoxFuture<'_, Result<AppendNoteResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::AppendNote {
            note_id,
            addition,
            reply,
        }))
    }
}

/// How many decided, cancelled or expired approval IDs the window remembers, so a
/// second press or a late callback for one of them is answered once and then ignored.
pub const SETTLED_APPROVAL_MEMORY: usize = 64;

/// Maximum number of secret-free, device-local MCP tool-call audit records kept
/// in memory for the Recent Activity section (R7, R9).
pub const MAX_MCP_AUDIT_EVENTS: usize = 100;

/// Live result of the loopback `Test endpoint` self-test in MCP Settings (R7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum McpProbeState {
    /// No self-test has been run since the server started.
    #[default]
    Idle,
    /// Authenticated loopback `initialize` + `ping` is in flight.
    Testing,
    /// Self-test succeeded with round-trip latency in milliseconds.
    Ok { elapsed_ms: u64 },
    /// Self-test failed with a secret-redacted localized summary.
    Err { message: String },
}

/// A keyboard stop of the MCP settings page or of the approval banner, in the order
/// Tab walks them. Each stop has one focus handle for the life of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpStop {
    /// The start/stop switch at the head of the page.
    Enabled,
    /// Copy the loopback endpoint URL.
    CopyUrl,
    /// Copy the active client preset configuration snippet.
    CopyPreset,
    /// Run the loopback endpoint self-test.
    TestEndpoint,
    /// Unfold or fold the advanced port and token section.
    Advanced,
    /// The port field; its focus handle belongs to the text field itself.
    Port,
    /// Apply the typed port.
    PortApply,
    /// Switch to an automatic port.
    PortAuto,
    /// Show or hide the token.
    TokenReveal,
    /// Copy the token.
    TokenCopy,
    /// Ask to rotate the token.
    TokenRotate,
    /// Confirm the rotation.
    RotateConfirm,
    /// Keep the token.
    RotateCancel,
    /// Clear the in-memory Recent Activity audit log.
    AuditClear,
    /// Unfold or fold the long content of the displayed approval.
    ApprovalExpand,
    /// Reject every queued approval at once (only shown when > 1 pending).
    ApprovalRejectAll,
    /// Reject the displayed approval.
    ApprovalDeny,
    /// Approve the displayed approval.
    ApprovalApprove,
}

impl McpStop {
    /// How many stops there are.
    pub const COUNT: usize = Self::ApprovalApprove as usize + 1;

    /// The index of this stop's focus handle.
    #[must_use]
    pub const fn slot(self) -> usize {
        self as usize
    }

    /// Whether the stop is in the approval banner rather than on the settings page.
    #[must_use]
    pub const fn in_banner(self) -> bool {
        matches!(
            self,
            Self::ApprovalExpand
                | Self::ApprovalRejectAll
                | Self::ApprovalDeny
                | Self::ApprovalApprove
        )
    }
}

/// Controller held by `ShelluneView` for the device-local MCP Server (R1, R7, R8, R11).
pub struct McpController {
    /// Device-local `mcp.json` store.
    pub store: McpSettingsStore,
    /// Current device-local settings (`enabled` defaults to `false`, `port` defaults to `0`).
    pub settings: McpSettings,
    /// Whether this window is allowed to open loopback sockets (false in offline capture).
    pub online: bool,
    /// Load error when `mcp.json` on disk was corrupt, newer, or rejected for secret keys.
    /// While set, saves refuse to overwrite the file on disk.
    pub read_problem: Option<String>,
    /// Last operational error (e.g. port in use, invalid port, bind/save failure).
    pub status_error: Option<String>,
    /// Non-fatal warning when OS keyring persistence failed and an in-memory token is active.
    pub token_warning: Option<String>,
    /// Active Bearer Token kept zeroized in memory (`SecretString`) and persisted in `AppSecret::McpToken`.
    pub token: Option<SecretString>,
    /// Whether this window already attempted a read-only keyring hydration while stopped.
    pub token_hydrated: bool,
    /// Whether the Bearer Token is currently revealed in the MCP Settings page.
    pub token_revealed: bool,
    /// 30-second auto-hide timer running only while `token_revealed` is `true` (R7).
    pub token_reveal_timer: Option<gpui::Task<()>>,
    /// Active client configuration preset tab in MCP Settings (R7).
    pub client_preset: McpClientPreset,
    /// Whether the `Generic` preset tab is showing `stdio` instead of Streamable HTTP.
    pub generic_stdio: bool,
    /// Latest loopback `Test endpoint` self-test state (R7).
    pub probe_state: McpProbeState,
    /// Monotonic generation counter invalidating stale self-test replies on stop/restart.
    pub probe_generation: u64,
    /// Port editor input field on the MCP Settings page (created once with the window).
    pub port_field: Entity<TextField>,
    /// Approval wait timeout passed to `McpServerConfig` (120s default; overridable in tests).
    pub approval_timeout: Duration,
    /// Running loopback `127.0.0.1` MCP Server and its dedicated Tokio runtime.
    pub handle: Option<McpServerHandle>,
    /// Backend RPC queue active while the server is running.
    pub backend_queue: Option<Arc<McpAsyncQueue<McpBackendCall>>>,
    /// GPUI task serving [`McpBackendCall`] requests.
    pub backend_task: Option<gpui::Task<()>>,
    /// GPUI task receiving [`PendingApproval`] requests from the approval channel.
    pub approval_task: Option<gpui::Task<()>>,
    /// Audit event queue active while the server is running (secret-free, device-local).
    pub audit_queue: Option<Arc<McpAsyncQueue<McpAuditEvent>>>,
    /// GPUI task receiving [`McpAuditEvent`] records into [`Self::audit_events`].
    pub audit_task: Option<gpui::Task<()>>,
    /// Bounded in-memory device-local Recent Activity audit ring buffer (at most 100 entries).
    pub audit_events: VecDeque<McpAuditEvent>,
    /// Scroll handle of the Recent Activity audit list on the settings page.
    pub audit_scroll: ScrollHandle,
    /// Whether the ambient topbar MCP status popover is currently open (R7).
    pub status_popover_open: bool,
    /// FIFO queue of live interactive approval prompts awaiting user decision.
    pub pending_approvals: VecDeque<PendingApproval>,
    /// Explicitly selected request in the multi-item approval queue (`None` = front).
    pub selected_approval: Option<Uuid>,
    /// Request whose `AppendNote` target note inline read-only preview is unfolded.
    pub approval_note_preview: Option<Uuid>,
    /// Scroll handle for the inline read-only note preview inside the approval banner.
    pub approval_note_preview_scroll: ScrollHandle,
    /// Scroll handle for the full content preview inside the approval banner.
    pub approval_scroll: ScrollHandle,
    /// When each queued approval reached this window, on the GPUI executor clock, so the
    /// banner can count down the seconds left before the server rejects it.
    pub approval_received: HashMap<Uuid, Instant>,
    /// The request whose long content the user unfolded; any other front request starts
    /// folded again.
    pub approval_expanded: Option<Uuid>,
    /// One-second repaint beat that runs only while an approval is waiting.
    pub approval_ticker: Option<gpui::Task<()>>,
    /// Frozen countdown used only by the static capture fixture.
    #[cfg(feature = "ui-capture")]
    pub capture_approval_seconds_left: Option<u64>,
    /// Whether the inline "rotate the token?" question is open on the settings page.
    pub token_rotate_confirm: bool,
    /// Whether the advanced port and token section is unfolded (window-local, not saved).
    pub advanced_open: bool,
    /// Scroll handle of the approval banner's details between its head and its footer.
    pub approval_body_scroll: ScrollHandle,
    /// Scroll handle of the bounded tool list on the settings page.
    pub tools_scroll: ScrollHandle,
    /// Focus handles of every [`McpStop`], made on the first draw that needs them.
    pub focus: OnceCell<Vec<FocusHandle>>,
    /// Whether Tab in the port field already walks on to the page's next stop.
    pub port_tab_wired: Cell<bool>,
    /// Requests already decided, cancelled or expired, newest last, at most
    /// [`SETTLED_APPROVAL_MEMORY`]. A press bound to one of them does nothing more.
    pub settled_approvals: VecDeque<Uuid>,
    /// Requests that ended on their own (timeout or client cancel) since the window
    /// last said so.
    pub expired_unreported: usize,
    /// The request the banner showed when the keyboard last arrived in it or answered
    /// in it; Approve from the keyboard acts only on that request.
    pub approval_key_front: Option<Uuid>,
    /// Set while a press on one of the banner's buttons bubbles up, so the banner's
    /// own press handler leaves the keyboard alone.
    pub banner_button_down: bool,
    /// Where the keyboard was when it was brought into the banner (F6 or a press on
    /// its surface), so leaving the banner hands it back there.
    pub banner_return: Option<FocusHandle>,
    /// Test seam: what the clipboard reads back after a copy, instead of the real read.
    #[cfg(test)]
    pub clipboard_readback: Option<Option<String>>,
}

impl McpController {
    /// Loads `mcp.json` safely, defaulting to disabled (`enabled: false`, `port: 0`)
    /// without starting any network listener (R1, R7).
    #[must_use]
    pub fn load(store: McpSettingsStore, online: bool, port_field: Entity<TextField>) -> Self {
        let (settings, err) = store.load_reported();
        Self {
            store,
            settings,
            online,
            read_problem: err.map(|error| error.to_string()),
            status_error: None,
            token_warning: None,
            token: None,
            token_hydrated: false,
            token_revealed: false,
            token_reveal_timer: None,
            client_preset: McpClientPreset::ClaudeCode,
            generic_stdio: false,
            probe_state: McpProbeState::Idle,
            probe_generation: 0,
            port_field,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            handle: None,
            backend_queue: None,
            backend_task: None,
            approval_task: None,
            audit_queue: None,
            audit_task: None,
            audit_events: VecDeque::new(),
            audit_scroll: ScrollHandle::new(),
            status_popover_open: false,
            pending_approvals: VecDeque::new(),
            selected_approval: None,
            approval_note_preview: None,
            approval_note_preview_scroll: ScrollHandle::new(),
            approval_scroll: ScrollHandle::new(),
            approval_received: HashMap::new(),
            approval_expanded: None,
            approval_ticker: None,
            #[cfg(feature = "ui-capture")]
            capture_approval_seconds_left: None,
            token_rotate_confirm: false,
            advanced_open: false,
            approval_body_scroll: ScrollHandle::new(),
            tools_scroll: ScrollHandle::new(),
            focus: OnceCell::new(),
            port_tab_wired: Cell::new(false),
            settled_approvals: VecDeque::new(),
            expired_unreported: 0,
            approval_key_front: None,
            banner_button_down: false,
            banner_return: None,
            #[cfg(test)]
            clipboard_readback: None,
        }
    }

    /// Remembers that `request_id` has been answered or has ended, forgetting the
    /// oldest remembered one past [`SETTLED_APPROVAL_MEMORY`].
    pub fn remember_settled(&mut self, request_id: Uuid) {
        if self.settled_approvals.contains(&request_id) {
            return;
        }
        if self.settled_approvals.len() >= SETTLED_APPROVAL_MEMORY {
            self.settled_approvals.pop_front();
        }
        self.settled_approvals.push_back(request_id);
    }

    /// Whether `request_id` was already answered or ended in this window.
    #[must_use]
    pub fn was_settled(&self, request_id: Uuid) -> bool {
        self.settled_approvals.contains(&request_id)
    }

    /// Whether the loopback MCP Server is currently listening on `127.0.0.1`.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.handle.is_some()
    }

    /// Active Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`), when running.
    #[must_use]
    pub fn endpoint_url(&self) -> Option<String> {
        self.handle.as_ref().map(McpServerHandle::endpoint_url)
    }

    /// Bound loopback port, when running.
    #[cfg(test)]
    #[must_use]
    pub fn bound_port(&self) -> Option<u16> {
        self.handle.as_ref().map(McpServerHandle::port)
    }

    /// Appends one bounded, secret-free audit record into the device-local ring buffer.
    pub fn push_audit_event(&mut self, event: McpAuditEvent) {
        if self.audit_events.len() >= MAX_MCP_AUDIT_EVENTS {
            self.audit_events.pop_front();
        }
        self.audit_events.push_back(event);
    }

    /// Clears all in-memory Recent Activity audit records.
    pub fn clear_audit_events(&mut self) {
        self.audit_events.clear();
    }

    /// Returns the `(0-based index, pending approval)` currently displayed in the
    /// approval banner, honoring [`Self::selected_approval`] or falling back to front.
    #[must_use]
    pub fn displayed_approval(&self) -> Option<(usize, &PendingApproval)> {
        if let Some(selected) = self.selected_approval
            && let Some(pos) = self
                .pending_approvals
                .iter()
                .position(|pending| pending.request_id() == selected)
        {
            return self.pending_approvals.get(pos).map(|p| (pos, p));
        }
        self.pending_approvals.front().map(|p| (0, p))
    }

    /// Stops the server immediately, cancels all pending approval prompts,
    /// closes the backend RPC queue, and releases the `127.0.0.1` port (R1, R7).
    pub fn stop_server(&mut self) {
        // Drop queued approval prompts first so waiting callers fail immediately.
        let dropped: Vec<Uuid> = self
            .pending_approvals
            .drain(..)
            .map(|pending| pending.request_id())
            .collect();
        for request_id in dropped {
            self.remember_settled(request_id);
        }
        self.forget_settled_approvals();
        self.probe_state = McpProbeState::Idle;
        self.probe_generation = self.probe_generation.wrapping_add(1);
        self.status_popover_open = false;
        // Close the backend and audit queues and cancel GPUI background tasks.
        if let Some(queue) = self.backend_queue.take() {
            queue.close();
        }
        if let Some(queue) = self.audit_queue.take() {
            queue.close();
        }
        self.approval_task = None;
        self.backend_task = None;
        self.audit_task = None;
        // Stop the loopback listener and tear down its Tokio runtime.
        if let Some(handle) = self.handle.take() {
            handle.stop();
        }
    }

    /// Removes any queued approval prompts whose waiting MCP call has already
    /// timed out or been cancelled. Returns `true` if any item was removed.
    ///
    /// Each removed request is remembered as settled and counted once in
    /// [`Self::expired_unreported`], so the window says it ended exactly once.
    pub fn prune_cancelled_approvals(&mut self) -> bool {
        let mut ended = Vec::new();
        self.pending_approvals.retain(|pending| {
            let cancelled = pending.is_cancelled();
            if cancelled {
                ended.push(pending.request_id());
            }
            !cancelled
        });
        for request_id in &ended {
            if !self.was_settled(*request_id) {
                self.expired_unreported += 1;
            }
            self.remember_settled(*request_id);
        }
        self.forget_settled_approvals();
        !ended.is_empty()
    }

    /// Drops the arrival times and the unfolded mark of approvals no longer queued,
    /// and stops the countdown beat once nothing waits.
    pub fn forget_settled_approvals(&mut self) {
        let queued: Vec<Uuid> = self
            .pending_approvals
            .iter()
            .map(PendingApproval::request_id)
            .collect();
        self.approval_received.retain(|id, _| queued.contains(id));
        if self
            .approval_expanded
            .is_some_and(|id| !queued.contains(&id))
        {
            self.approval_expanded = None;
        }
        if self
            .selected_approval
            .is_some_and(|id| !queued.contains(&id))
        {
            self.selected_approval = None;
        }
        if self
            .approval_note_preview
            .is_some_and(|id| !queued.contains(&id))
        {
            self.approval_note_preview = None;
        }
        if queued.is_empty() {
            self.approval_ticker = None;
        }
    }
}

impl Drop for McpController {
    fn drop(&mut self) {
        self.stop_server();
    }
}

/// Returns a masked representation of a Bearer Token so the Settings page never
/// exposes the raw token by default.
#[must_use]
pub fn masked_token_preview(token: &SecretString) -> String {
    let raw = token.expose();
    let char_count = raw.chars().count();
    if char_count <= 8 {
        return "••••••••".to_owned();
    }
    let prefix: String = raw.chars().take(6).collect();
    let suffix: String = raw
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}••••••••••••{suffix}")
}
