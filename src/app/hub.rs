//! Process-level multi-window coordinator (`AppHub`) and display-clamped window geometry (R5, R12).
//!
//! Replaces the legacy single-window `MainWindow` global. `AppHub` maintains the registry
//! of all open Shellune windows and the last-active window, coordinates cross-window
//! store/preference/keymap/Vault synchronization, aggregates process-wide transfer
//! summaries, and hosts the process-singleton local MCP Server so closing a single
//! window never disconnects sibling windows or tears down MCP.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, BorrowAppContext, Bounds, Global, Pixels, Point, WindowBounds, WindowHandle, WindowId, px,
    size,
};
use shellune_core::{SavedWindowBounds, SecretString, WindowWorkspace, WorkspaceSnapshot};
use shellune_mcp::{
    ActiveMcpSession, McpAuditEvent, McpBackendError, McpHostAccess, McpServerHandle,
    PendingApproval,
};
use shellune_storage::{
    LockPolicy, McpAuditStore, McpSettings, Preferences, SecretStore, VaultContent, WorkspaceStore,
};
use shellune_sync::{ConflictReport, SyncConfig, SyncState};
use uuid::Uuid;

use crate::app::DEFAULT_WINDOW_SIZE;
use crate::app::mcp::{
    MAX_MCP_AUDIT_EVENTS, McpAsyncQueue, McpBackendCall, SETTLED_APPROVAL_MEMORY,
};
use crate::app::transfers::TransferSummary;
use crate::app::view::ShelluneView;

/// Minimum window dimensions enforced by `WindowOptions::window_min_size` and bounds
/// clamping (R5).
pub const MIN_WINDOW_SIZE: (f32, f32) = (720.0, 480.0);

/// Pixel cascade offset applied when opening an additional window without explicit saved bounds.
const NEW_WINDOW_STAGGER_PX: f32 = 28.0;

/// Process-singleton local MCP server runtime shared across all windows sharing one data root (R5).
#[derive(Default)]
pub struct SharedMcpState {
    /// Device-local settings (`enabled` defaults to `false`, `port` defaults to `0`).
    pub settings: McpSettings,
    /// Last operational error (e.g. port in use, invalid port, bind/save failure).
    pub status_error: Option<String>,
    /// Non-fatal warning when OS keyring persistence failed and an in-memory token is active.
    pub token_warning: Option<String>,
    /// Active Bearer Token kept zeroized in memory (`SecretString`) and persisted in `AppSecret::McpToken`.
    pub token: Option<SecretString>,
    /// Whether this data root already attempted a read-only keyring hydration while stopped.
    pub token_hydrated: bool,
    /// Running loopback `127.0.0.1` MCP Server and its dedicated Tokio runtime.
    pub handle: Option<McpServerHandle>,
    /// Backend RPC queue active while the server is running.
    pub backend_queue: Option<Arc<McpAsyncQueue<crate::app::mcp::QueuedMcpCall>>>,
    /// App-level GPUI task serving [`McpBackendCall`] requests across all open windows.
    pub backend_task: Option<gpui::Task<()>>,
    /// App-level GPUI task receiving [`PendingApproval`] requests from the approval channel.
    pub approval_task: Option<gpui::Task<()>>,
    /// Audit event queue active while the server is running (secret-free, device-local).
    pub audit_queue: Option<Arc<McpAsyncQueue<McpAuditEvent>>>,
    /// App-level GPUI task receiving [`McpAuditEvent`] records into [`Self::audit_events`].
    pub audit_task: Option<gpui::Task<()>>,
    /// Device-local `mcp_audit.json` store for persistent audit logging (R9).
    pub audit_store: Option<McpAuditStore>,
    /// Non-fatal load error when `mcp_audit.json` on disk was corrupt, newer, or rejected.
    /// While set, disk writes (`append`/`clear`) are skipped so the file on disk is never overwritten (R9, R10).
    pub audit_read_problem: Option<String>,
    /// Non-fatal write warning when saving/appending `mcp_audit.json` failed (R9).
    pub audit_write_warning: Option<String>,
    /// App-level GPUI task refreshing connected client lists when sessions connect or disconnect (R9).
    pub clients_refresh_task: Option<gpui::Task<()>>,
    /// Bounded in-memory device-local Recent Activity audit ring buffer (at most 500 entries).
    pub audit_events: VecDeque<McpAuditEvent>,
    /// In-flight command waits, keyed by the approval/audit ID. No command text.
    pub running_commands: Vec<(Uuid, String)>,
    /// FIFO queue of live interactive approval prompts awaiting human decision in the active window.
    pub pending_approvals: VecDeque<PendingApproval>,
    /// When each queued approval arrived on the GPUI executor clock.
    pub approval_received: HashMap<Uuid, Instant>,
    /// One-second repaint beat running on the App executor only while an approval is waiting.
    pub approval_ticker: Option<gpui::Task<()>>,
    /// Requests already decided, cancelled or expired, newest last.
    pub settled_approvals: VecDeque<Uuid>,
    /// Requests that ended on their own since last toast notification.
    pub expired_unreported: usize,
}

impl SharedMcpState {
    /// Whether the loopback MCP server is currently listening.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.handle.is_some()
    }

    /// Active Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`), when running.
    #[must_use]
    pub fn endpoint_url(&self) -> Option<String> {
        self.handle.as_ref().map(McpServerHandle::endpoint_url)
    }

    /// Snapshot of currently connected MCP client sessions sorted by most recent activity (R9).
    #[must_use]
    pub fn active_sessions(&self) -> Vec<ActiveMcpSession> {
        self.handle
            .as_ref()
            .map(McpServerHandle::active_sessions)
            .unwrap_or_default()
    }

    /// Revokes one active MCP client session and cancels any pending approvals for it (R9).
    pub fn revoke_session(&mut self, session_id: &str) -> bool {
        let revoked = self
            .handle
            .as_ref()
            .is_some_and(|handle| handle.revoke_session(session_id));
        let mut remaining = VecDeque::with_capacity(self.pending_approvals.len());
        while let Some(pending) = self.pending_approvals.pop_front() {
            if pending.request().caller.session_id == session_id {
                let request_id = pending.request_id();
                let _ = pending.deny(Some(
                    "MCP client session was revoked in Shellune".to_owned(),
                ));
                self.remember_settled(request_id);
            } else {
                remaining.push_back(pending);
            }
        }
        self.pending_approvals = remaining;
        self.forget_settled_approvals();
        revoked
    }

    /// Immediately cancels every queued pending approval prompt (for example on Bearer Token
    /// rotation so stale banners vanish immediately across all windows, R8).
    pub fn cancel_all_pending_approvals(&mut self, reason: &str) {
        let drained: Vec<PendingApproval> = self.pending_approvals.drain(..).collect();
        for pending in drained {
            let request_id = pending.request_id();
            let _ = pending.deny(Some(reason.to_owned()));
            self.remember_settled(request_id);
        }
        self.forget_settled_approvals();
    }

    /// Bound loopback port, when running.
    #[cfg(test)]
    #[must_use]
    pub fn bound_port(&self) -> Option<u16> {
        self.handle.as_ref().map(McpServerHandle::port)
    }

    /// Remembers that `request_id` has been answered or has ended.
    pub fn remember_settled(&mut self, request_id: Uuid) {
        if self.settled_approvals.contains(&request_id) {
            return;
        }
        if self.settled_approvals.len() >= SETTLED_APPROVAL_MEMORY {
            self.settled_approvals.pop_front();
        }
        self.settled_approvals.push_back(request_id);
    }

    /// Whether `request_id` was already answered or ended.
    #[must_use]
    pub fn was_settled(&self, request_id: Uuid) -> bool {
        self.settled_approvals.contains(&request_id)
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

    /// Removes any queued approval prompts whose waiting MCP call has already timed out
    /// or been cancelled.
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

    /// Drops arrival timestamps of settled approvals and stops the ticker once empty.
    pub fn forget_settled_approvals(&mut self) {
        let queued: Vec<Uuid> = self
            .pending_approvals
            .iter()
            .map(PendingApproval::request_id)
            .collect();
        self.approval_received.retain(|id, _| queued.contains(id));
        if queued.is_empty() {
            self.approval_ticker = None;
        }
    }

    /// Stops the server immediately, cancels all pending approvals, closes RPC/audit
    /// queues, and releases the `127.0.0.1` loopback port.
    pub fn stop_server(&mut self) {
        self.running_commands.clear();
        let dropped: Vec<Uuid> = self
            .pending_approvals
            .drain(..)
            .map(|pending| pending.request_id())
            .collect();
        for request_id in dropped {
            self.remember_settled(request_id);
        }
        self.forget_settled_approvals();
        if let Some(queue) = self.backend_queue.take() {
            queue.close();
        }
        if let Some(queue) = self.audit_queue.take() {
            queue.close();
        }
        self.approval_task = None;
        self.backend_task = None;
        self.audit_task = None;
        self.clients_refresh_task = None;
        if let Some(handle) = self.handle.take() {
            handle.stop();
        }
    }
}

impl Drop for SharedMcpState {
    fn drop(&mut self) {
        self.stop_server();
    }
}

/// Process-shared Vault lock and unlocked-content state across windows (R5).
#[derive(Default)]
pub struct SharedVaultState {
    /// Whether any window has published Vault state into the hub yet.
    pub initialized: bool,
    /// Whether the Vault is currently locked.
    pub locked: bool,
    /// Active lock policy, when published.
    pub policy: Option<LockPolicy>,
    /// Active biometric switch, when published.
    pub biometric: Option<bool>,
    /// Configured idle lock timeout in minutes (`None` = disabled), when published.
    pub idle_lock_minutes: Option<Option<u16>>,
    /// Whether a local master passphrase file is active.
    pub has_local_master: Option<bool>,
    /// Unlocked Vault content snapshot (always `None` while locked).
    pub content: Option<VaultContent>,
    /// Unlocked local master unseal secret (always `None` while locked).
    pub local_unseal_secret: Option<SecretString>,
}

impl SharedVaultState {
    /// Clears all in-memory Vault secrets and marks the Vault locked.
    pub fn mark_locked(&mut self) {
        self.initialized = true;
        self.locked = true;
        self.content = None;
        self.local_unseal_secret = None;
    }

    /// Publishes the latest lock settings and unlocked state (or clears secrets if locked).
    #[allow(clippy::too_many_arguments)]
    pub fn publish(
        &mut self,
        locked: bool,
        policy: LockPolicy,
        biometric: bool,
        idle_lock_minutes: Option<u16>,
        has_local_master: bool,
        content: Option<VaultContent>,
        local_unseal_secret: Option<SecretString>,
    ) {
        self.initialized = true;
        self.locked = locked;
        self.policy = Some(policy);
        self.biometric = Some(biometric);
        self.idle_lock_minutes = Some(idle_lock_minutes);
        self.has_local_master = Some(has_local_master);
        if locked {
            self.content = None;
            self.local_unseal_secret = None;
        } else {
            self.content = content;
            self.local_unseal_secret = local_unseal_secret;
        }
    }
}

/// Process-shared WebDAV sync configuration, status, error and conflict summary across windows (R5).
#[derive(Clone, Debug, Default)]
pub struct SharedSyncState {
    /// Whether any window has published sync state into the hub yet.
    pub initialized: bool,
    /// Saved WebDAV configuration.
    pub config: Option<SyncConfig>,
    /// Last persisted sync state (timestamps, last result, conflict marker).
    pub state: SyncState,
    /// Latest live failure string, if any.
    pub failure: Option<String>,
    /// Latest live conflict report awaiting user choice, if any.
    pub conflict: Option<ConflictReport>,
    /// Whether an automatic sync was deferred because the Vault is locked.
    pub deferred_locked: bool,
    /// Sync is paused at data a newer build wrote, and on which side (R7).
    pub paused: Option<shellune_sync::FormatSide>,
}

/// Shared map of each open window's latest transfer summary for process-wide topbar pills (R5).
pub type SharedTransferSummaries = Rc<RefCell<HashMap<WindowId, TransferSummary>>>;

/// Shared ordered snapshots of every open window's layout and bounds for multi-window
/// `workspace.json` v2 persistence (R5). Ordered by each window's display number (`#1`, `#2`, …).
pub type SharedWindowWorkspaces = Rc<RefCell<Vec<(usize, WindowId, WindowWorkspace)>>>;

/// Events broadcast by [`AppHub`] across sibling windows sharing one data root (R5).
#[derive(Clone)]
pub enum HubBroadcast {
    /// Persistent stores changed on disk (hosts, groups, trust, forwards, snippets, notes, ai_providers).
    Stores,
    /// Preferences or keymap changed (carried in-memory so theme/locale/zoom/terminal/keymap sync immediately).
    Preferences(Box<Preferences>),
    /// Vault was locked; sibling windows must immediately clear in-memory secrets.
    VaultLocked,
    /// Vault was unlocked or its content/policy changed; sibling windows should adopt the latest state.
    VaultSynced,
    /// Singleton MCP state changed (enabled/stopped/port/token/approvals/audit).
    McpUpdated,
    /// WebDAV sync configuration, status, error, or conflict summary changed.
    SyncUpdated,
}

struct RegisteredWindow {
    id: WindowId,
    number: usize,
    handle: WindowHandle<ShelluneView>,
    bounds: Option<SavedWindowBounds>,
    data_root: PathBuf,
}

struct RootHubState {
    mcp: Rc<RefCell<SharedMcpState>>,
    vault: Rc<RefCell<SharedVaultState>>,
    sync: Rc<RefCell<SharedSyncState>>,
    transfers: SharedTransferSummaries,
    workspaces: SharedWindowWorkspaces,
    secrets: Option<Arc<dyn SecretStore>>,
    sync_leader: Option<WindowId>,
    update_leader: Option<WindowId>,
}

impl Default for RootHubState {
    fn default() -> Self {
        Self {
            mcp: Rc::new(RefCell::new(SharedMcpState::default())),
            vault: Rc::new(RefCell::new(SharedVaultState::default())),
            sync: Rc::new(RefCell::new(SharedSyncState::default())),
            transfers: Rc::new(RefCell::new(HashMap::new())),
            workspaces: Rc::new(RefCell::new(Vec::new())),
            secrets: None,
            sync_leader: None,
            update_leader: None,
        }
    }
}

/// Process-level multi-window coordinator registered as a GPUI [`Global`] (R5).
pub struct AppHub {
    windows: Vec<RegisteredWindow>,
    last_active: Option<WindowId>,
    next_window_number: usize,
    quitting: bool,
    roots: HashMap<PathBuf, RootHubState>,
}

impl Default for AppHub {
    fn default() -> Self {
        Self {
            windows: Vec::new(),
            last_active: None,
            next_window_number: 1,
            quitting: false,
            roots: HashMap::new(),
        }
    }
}

impl Global for AppHub {}

impl AppHub {
    /// Ensures an [`AppHub`] global exists on `cx` and registers the process-wide
    /// `on_app_quit` freeze hook once (R5).
    pub fn ensure(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
            cx.on_app_quit(|cx| {
                Self::begin_app_quit(cx);
                async {}
            })
            .detach();
        }
    }

    /// Freezes multi-window `workspace.json` persistence right as the application quits
    /// (called from `cx.on_app_quit`), capturing all surviving windows once so per-window
    /// teardown in [`Self::unregister_window`] never strips closing windows from the saved
    /// multi-window snapshot (R5).
    pub fn begin_app_quit(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        type QuitWindowEntry = (usize, WindowId, WindowHandle<ShelluneView>);
        let open: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
        let by_root: Vec<(PathBuf, Vec<QuitWindowEntry>)> =
            cx.update_global::<Self, _>(|hub, _cx| {
                hub.quitting = true;
                let mut grouped: HashMap<PathBuf, Vec<QuitWindowEntry>> = HashMap::new();
                for win in &hub.windows {
                    if open.contains(&win.id) {
                        grouped
                            .entry(win.data_root.clone())
                            .or_default()
                            .push((win.number, win.id, win.handle));
                    }
                }
                for list in grouped.values_mut() {
                    list.sort_by_key(|(num, _, _)| *num);
                }
                grouped.into_iter().collect()
            });

        for (data_root, entries) in by_root {
            let blocked = entries.iter().any(|(_, _, handle)| {
                handle
                    .read_with(cx, |view, _| view.restore_persistence_blocked())
                    .unwrap_or(false)
            });
            if blocked {
                // An unanswered Ask prompt (or windows still being reopened for its
                // Restore answer) must leave workspace.json exactly as saved (R7).
                continue;
            }
            let existing_published: HashMap<WindowId, WindowWorkspace> = cx
                .try_global::<Self>()
                .and_then(|hub| hub.roots.get(&data_root))
                .map(|root| {
                    root.workspaces
                        .borrow()
                        .iter()
                        .map(|(_, wid, ws)| (*wid, ws.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let mut captured: Vec<(usize, WindowId, WindowWorkspace)> = Vec::new();
            let mut any_persist = false;
            for (num, wid, handle) in entries {
                if let Ok(Some((ws, persist))) =
                    handle.read_with(cx, |view, _| view.capture_for_app_quit())
                {
                    if persist {
                        any_persist = true;
                        captured.push((num, wid, ws));
                    } else if let Some(prev) = existing_published.get(&wid) {
                        // A window whose `layout_persist` was turned off (e.g. by
                        // `close_all_sessions` during `confirm_close_app` or still on
                        // `Startup::Splash`) must keep its previously published layout
                        // instead of overwriting `workspace.json` with an empty window (R5).
                        any_persist = true;
                        captured.push((num, wid, prev.clone()));
                    }
                }
            }
            if any_persist && !captured.is_empty() {
                captured.sort_by_key(|(num, _, _)| *num);
                let windows: Vec<WindowWorkspace> =
                    captured.iter().map(|(_, _, w)| w.clone()).collect();
                if let Ok(snapshot) = WorkspaceSnapshot::from_windows(windows) {
                    let _ = WorkspaceStore::at(&data_root).save(&snapshot);
                }
                cx.update_global::<Self, ()>(|hub, _cx| {
                    if let Some(root) = hub.roots.get(&data_root) {
                        *root.workspaces.borrow_mut() = captured;
                    }
                });
            }
        }
    }

    /// Registers a window handle in the hub and returns its stable display number (`#1`, `#2`, ...).
    pub fn register_window(
        handle: WindowHandle<ShelluneView>,
        data_root: PathBuf,
        bounds: Option<SavedWindowBounds>,
        cx: &mut App,
    ) -> usize {
        Self::ensure(cx);
        let id = handle.window_id();
        cx.update_global::<Self, usize>(|hub, _cx| {
            if let Some(existing) = hub.windows.iter_mut().find(|w| w.id == id) {
                existing.handle = handle;
                if bounds.is_some() {
                    existing.bounds = bounds;
                }
                existing.data_root = data_root.clone();
                return existing.number;
            }
            let number = hub.next_window_number;
            hub.next_window_number = hub.next_window_number.saturating_add(1);
            hub.windows.push(RegisteredWindow {
                id,
                number,
                handle,
                bounds,
                data_root: data_root.clone(),
            });
            hub.last_active = Some(id);
            let root = hub.roots.entry(data_root).or_default();
            if root.sync_leader.is_none() {
                root.sync_leader = Some(id);
            }
            if root.update_leader.is_none() {
                root.update_leader = Some(id);
            }
            number
        })
    }

    /// Registers an existing test window handle in the hub so application-level hooks
    /// (`reopen_main_window`, `allow_termination`) can inspect it.
    #[cfg(test)]
    pub fn register_window_for_test(cx: &mut App, handle: WindowHandle<ShelluneView>) {
        let data_root = handle
            .read_with(cx, |view, _| view.data_root_for_test())
            .unwrap_or_else(|_| PathBuf::new());
        Self::register_window(handle, data_root, None, cx);
    }

    /// Unregisters a closed window. If sibling windows remain for `data_root`, keeps the
    /// singleton MCP server running and promotes a new sync/update leader if needed; if
    /// no windows remain for `data_root`, drops its root state and stops MCP cleanly.
    pub fn unregister_window(id: WindowId, data_root: &Path, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let open_now = cx.windows().len();
        let (notify_targets, promoted_sync, promoted_update, should_resave_siblings) = cx
            .update_global::<Self, _>(|hub, _cx| {
                hub.windows.retain(|w| w.id != id);
                if hub.last_active == Some(id) {
                    hub.last_active = hub.windows.last().map(|w| w.id);
                }
                let remaining_for_root: Vec<(WindowId, WindowHandle<ShelluneView>)> = hub
                    .windows
                    .iter()
                    .filter(|w| w.data_root == data_root)
                    .map(|w| (w.id, w.handle))
                    .collect();
                let mut promoted_sync = None;
                let mut promoted_update = None;
                let mut should_resave_siblings = false;
                let app_tearing_down = hub.quitting || open_now == 0;
                if let Some(root) = hub.roots.get_mut(data_root) {
                    root.transfers.borrow_mut().remove(&id);
                    if remaining_for_root.is_empty() {
                        root.mcp.borrow_mut().stop_server();
                        hub.roots.remove(data_root);
                    } else {
                        // Only remove the closed window from `workspace.json` when this
                        // is a genuine single-window close while the app stays alive
                        // (NOT during `on_app_quit` multi-window teardown) (R5).
                        if !app_tearing_down {
                            let mut workspaces = root.workspaces.borrow_mut();
                            workspaces.retain(|(_, wid, _)| *wid != id);
                            should_resave_siblings = !workspaces.is_empty();
                        }
                        let (next_leader_id, next_leader_handle) = remaining_for_root[0];
                        if root.sync_leader == Some(id) {
                            root.sync_leader = Some(next_leader_id);
                            promoted_sync = Some(next_leader_handle);
                        }
                        if root.update_leader == Some(id) {
                            root.update_leader = Some(next_leader_id);
                            promoted_update = Some(next_leader_handle);
                        }
                    }
                }
                let targets: Vec<WindowHandle<ShelluneView>> = remaining_for_root
                    .into_iter()
                    .map(|(_, handle)| handle)
                    .collect();
                (
                    targets,
                    promoted_sync,
                    promoted_update,
                    should_resave_siblings,
                )
            });

        if should_resave_siblings {
            let any_persist = notify_targets.iter().any(|handle| {
                handle
                    .read_with(cx, |view, _| {
                        view.layout_persist_enabled() && !view.restore_persistence_blocked()
                    })
                    .unwrap_or(false)
            });
            if any_persist {
                let windows: Vec<WindowWorkspace> = cx
                    .try_global::<Self>()
                    .and_then(|hub| hub.roots.get(data_root))
                    .map(|root| {
                        root.workspaces
                            .borrow()
                            .iter()
                            .map(|(_, _, w)| w.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if !windows.is_empty()
                    && let Ok(snapshot) = WorkspaceSnapshot::from_windows(windows)
                {
                    let _ = WorkspaceStore::at(data_root).save(&snapshot);
                }
            }
        }

        // Notify surviving windows so the newly active window picks up any pending MCP
        // approval banner, refreshes sibling-window menus/transfer pill, and starts
        // background Sync/Update polling if newly promoted to leader (R5).
        if !notify_targets.is_empty() || promoted_sync.is_some() || promoted_update.is_some() {
            cx.defer(move |cx| {
                if let Some(handle) = promoted_sync {
                    let _ = handle.update(cx, |view, _window, cx| view.start_sync(cx));
                }
                if let Some(handle) = promoted_update {
                    let _ = handle.update(cx, |view, _window, cx| view.start_updates(cx));
                }
                for handle in notify_targets {
                    let _ = handle.update(cx, |_view, _window, cx| cx.notify());
                }
            });
        }
    }

    /// Records that `id` just became the active/focused window and refreshes sibling
    /// windows so the MCP approval banner follows focus immediately (R5).
    pub fn note_window_active(id: WindowId, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (changed, notify_targets) = cx
            .update_global::<Self, (bool, Vec<WindowHandle<ShelluneView>>)>(|hub, _cx| {
                if !hub.windows.iter().any(|w| w.id == id) {
                    return (false, Vec::new());
                }
                let previous = hub.last_active;
                if previous == Some(id) {
                    return (false, Vec::new());
                }
                hub.last_active = Some(id);
                let data_root = hub
                    .windows
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.data_root.clone());
                let targets = data_root
                    .map(|root| {
                        hub.windows
                            .iter()
                            .filter(|w| w.data_root == root)
                            .map(|w| w.handle)
                            .collect()
                    })
                    .unwrap_or_default();
                (true, targets)
            });
        if changed && !notify_targets.is_empty() {
            cx.defer(move |cx| {
                for handle in notify_targets {
                    let _ = handle.update(cx, |_view, _window, cx| cx.notify());
                }
            });
        }
    }

    /// Records the latest observed screen geometry for `id`.
    pub fn update_window_bounds(id: WindowId, bounds: SavedWindowBounds, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, ()>(|hub, _cx| {
            if let Some(win) = hub.windows.iter_mut().find(|w| w.id == id) {
                win.bounds = Some(bounds);
            }
        });
    }

    /// Returns the shared process-singleton MCP state for `data_root`.
    pub fn mcp_shared(data_root: &Path, cx: &mut App) -> Rc<RefCell<SharedMcpState>> {
        Self::ensure(cx);
        cx.update_global::<Self, Rc<RefCell<SharedMcpState>>>(|hub, _cx| {
            Rc::clone(&hub.roots.entry(data_root.to_path_buf()).or_default().mcp)
        })
    }

    /// Returns the shared Vault coordinator state for `data_root`.
    pub fn vault_shared(data_root: &Path, cx: &mut App) -> Rc<RefCell<SharedVaultState>> {
        Self::ensure(cx);
        cx.update_global::<Self, Rc<RefCell<SharedVaultState>>>(|hub, _cx| {
            Rc::clone(&hub.roots.entry(data_root.to_path_buf()).or_default().vault)
        })
    }

    /// Returns the shared WebDAV sync state for `data_root`.
    pub fn sync_shared(data_root: &Path, cx: &mut App) -> Rc<RefCell<SharedSyncState>> {
        Self::ensure(cx);
        cx.update_global::<Self, Rc<RefCell<SharedSyncState>>>(|hub, _cx| {
            Rc::clone(&hub.roots.entry(data_root.to_path_buf()).or_default().sync)
        })
    }

    /// Returns the shared per-window transfer summary table for `data_root`.
    pub fn transfers_shared(data_root: &Path, cx: &mut App) -> SharedTransferSummaries {
        Self::ensure(cx);
        cx.update_global::<Self, SharedTransferSummaries>(|hub, _cx| {
            Rc::clone(
                &hub.roots
                    .entry(data_root.to_path_buf())
                    .or_default()
                    .transfers,
            )
        })
    }

    /// Returns the shared ordered per-window workspace snapshots for `data_root`.
    pub fn workspaces_shared(data_root: &Path, cx: &mut App) -> SharedWindowWorkspaces {
        Self::ensure(cx);
        cx.update_global::<Self, SharedWindowWorkspaces>(|hub, _cx| {
            Rc::clone(
                &hub.roots
                    .entry(data_root.to_path_buf())
                    .or_default()
                    .workspaces,
            )
        })
    }

    /// Stores or retrieves the process-shared credential store for `data_root`.
    pub fn register_secrets(data_root: &Path, secrets: Arc<dyn SecretStore>, cx: &mut App) {
        Self::ensure(cx);
        cx.update_global::<Self, ()>(|hub, _cx| {
            let root = hub.roots.entry(data_root.to_path_buf()).or_default();
            if root.secrets.is_none() {
                root.secrets = Some(secrets);
            }
        });
    }

    /// Returns the registered shared credential store for `data_root`, when one exists.
    #[must_use]
    pub fn shared_secrets(data_root: &Path, cx: &App) -> Option<Arc<dyn SecretStore>> {
        cx.try_global::<Self>()
            .and_then(|hub| hub.roots.get(data_root))
            .and_then(|root| root.secrets.clone())
    }

    /// Aggregates transfer summaries across all open windows sharing `transfers`,
    /// substituting `own` for `own_id` so the current window's latest state is always exact.
    #[must_use]
    pub fn aggregated_transfer_summary(
        transfers: &SharedTransferSummaries,
        own_id: Option<WindowId>,
        own: TransferSummary,
    ) -> TransferSummary {
        let mut total = own;
        let map = transfers.borrow();
        for (id, summary) in map.iter() {
            if Some(*id) == own_id {
                continue;
            }
            total.merge(*summary);
        }
        total
    }

    /// Priority rank of a [`TransferSummary`] for selecting which sibling window to open
    /// when a cross-window topbar transfer pill is clicked (`awaiting_overwrite > running >
    /// paused > failed`, R5).
    #[must_use]
    pub const fn transfer_summary_priority(summary: TransferSummary) -> Option<u8> {
        if summary.awaiting_overwrite > 0 {
            Some(4)
        } else if summary.running > 0 {
            Some(3)
        } else if summary.paused > 0 {
            Some(2)
        } else if summary.failed > 0 {
            Some(1)
        } else {
            None
        }
    }

    /// Picks the highest-priority open sibling window in `transfers` that has a visible
    /// transfer summary (`awaiting_overwrite > running > paused > failed`), returning
    /// `(window_id, priority)` and breaking ties deterministically by lowest [`WindowId`] (R5).
    #[must_use]
    pub fn select_transfer_target_window_with_priority(
        transfers: &SharedTransferSummaries,
        own_id: Option<WindowId>,
        open_ids: &[WindowId],
    ) -> Option<(WindowId, u8)> {
        let map = transfers.borrow();
        map.iter()
            .filter_map(|(&id, &summary)| {
                if Some(id) == own_id || !open_ids.contains(&id) {
                    return None;
                }
                let priority = Self::transfer_summary_priority(summary)?;
                Some((id, priority))
            })
            .max_by(|(id_a, prio_a), (id_b, prio_b)| {
                prio_a.cmp(prio_b).then_with(|| id_b.cmp(id_a))
            })
    }

    /// Returns whether `id` is the designated background sync leader for `data_root`.
    #[must_use]
    pub fn is_sync_leader(id: Option<WindowId>, data_root: &Path, cx: &App) -> bool {
        let Some(hub) = cx.try_global::<Self>() else {
            return true;
        };
        let Some(root) = hub.roots.get(data_root) else {
            return true;
        };
        match (id, root.sync_leader) {
            (Some(id), Some(leader)) => id == leader,
            (None, Some(_)) => false,
            _ => true,
        }
    }

    /// Returns whether `id` is the designated background update-check leader for `data_root`.
    #[must_use]
    pub fn is_update_leader(id: Option<WindowId>, data_root: &Path, cx: &App) -> bool {
        let Some(hub) = cx.try_global::<Self>() else {
            return true;
        };
        let Some(root) = hub.roots.get(data_root) else {
            return true;
        };
        match (id, root.update_leader) {
            (Some(id), Some(leader)) => id == leader,
            (None, Some(_)) => false,
            _ => true,
        }
    }

    /// Hit-tests a desktop screen point `(screen_x, screen_y)` against all open sibling
    /// windows sharing `data_root` (excluding `source_id`) for cross-window tab drop (R5).
    #[must_use]
    pub fn hit_test_sibling_window_for_root(
        source_id: Option<WindowId>,
        data_root: &Path,
        screen_x: f32,
        screen_y: f32,
        cx: &App,
    ) -> Option<WindowId> {
        let windows = Self::windows_for_root(data_root, cx);
        let candidates: Vec<(WindowId, Option<SavedWindowBounds>)> = windows
            .into_iter()
            .map(|(id, _, bounds)| (id, bounds))
            .collect();
        hit_test_sibling_window(
            source_id,
            screen_x,
            screen_y,
            &candidates,
            Self::last_active(cx),
        )
    }

    /// Returns all sibling windows sharing `data_root` (excluding `self_id`) with their
    /// display numbers `#N`, in stable registration order.
    #[must_use]
    pub fn sibling_windows(
        self_id: Option<WindowId>,
        data_root: &Path,
        cx: &App,
    ) -> Vec<(WindowId, usize, WindowHandle<ShelluneView>)> {
        let Some(hub) = cx.try_global::<Self>() else {
            return Vec::new();
        };
        let open: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
        hub.windows
            .iter()
            .filter(|w| w.data_root == data_root && Some(w.id) != self_id && open.contains(&w.id))
            .map(|w| (w.id, w.number, w.handle))
            .collect()
    }

    /// Returns all open windows sharing `data_root`, in registration order.
    #[must_use]
    pub fn windows_for_root(
        data_root: &Path,
        cx: &App,
    ) -> Vec<(
        WindowId,
        WindowHandle<ShelluneView>,
        Option<SavedWindowBounds>,
    )> {
        let Some(hub) = cx.try_global::<Self>() else {
            return Vec::new();
        };
        let open: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
        hub.windows
            .iter()
            .filter(|w| w.data_root == data_root && open.contains(&w.id))
            .map(|w| (w.id, w.handle, w.bounds))
            .collect()
    }

    /// Number of live windows registered for `data_root`.
    #[must_use]
    pub fn window_count_for_root(data_root: &Path, cx: &App) -> usize {
        Self::windows_for_root(data_root, cx).len()
    }

    /// Which window should currently render the MCP approval banner for `data_root` (R5).
    ///
    /// Routes to `last_active` when that window belongs to `data_root` and is alive;
    /// otherwise falls back to the first surviving window for `data_root`.
    #[must_use]
    pub fn approval_target_window(data_root: &Path, cx: &App) -> Option<WindowId> {
        let hub = cx.try_global::<Self>()?;
        let open: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
        if let Some(active) = hub.last_active
            && open.contains(&active)
            && hub
                .windows
                .iter()
                .any(|w| w.id == active && w.data_root == data_root)
        {
            return Some(active);
        }
        hub.windows
            .iter()
            .find(|w| w.data_root == data_root && open.contains(&w.id))
            .map(|w| w.id)
    }

    /// Returns the last-active window ID, when one is recorded.
    #[must_use]
    pub fn last_active(cx: &App) -> Option<WindowId> {
        cx.try_global::<Self>().and_then(|hub| hub.last_active)
    }

    /// Returns all registered window IDs in order.
    #[must_use]
    pub fn registered_ids(cx: &App) -> Vec<WindowId> {
        cx.try_global::<Self>()
            .map(|hub| hub.windows.iter().map(|w| w.id).collect())
            .unwrap_or_default()
    }

    /// Looks up the handle for one registered `WindowId`.
    #[must_use]
    pub fn handle_of(id: WindowId, cx: &App) -> Option<WindowHandle<ShelluneView>> {
        cx.try_global::<Self>()
            .and_then(|hub| hub.windows.iter().find(|w| w.id == id).map(|w| w.handle))
    }

    /// Returns all surviving registered window handles, prioritizing `last_active` first.
    #[must_use]
    pub fn all_surviving_handles(cx: &App) -> Vec<WindowHandle<ShelluneView>> {
        let open: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
        let Some(hub) = cx.try_global::<Self>() else {
            return cx
                .windows()
                .into_iter()
                .filter_map(|handle| handle.downcast::<ShelluneView>())
                .collect();
        };
        let mut ordered = Vec::new();
        if let Some(active) = hub.last_active
            && open.contains(&active)
            && let Some(win) = hub.windows.iter().find(|w| w.id == active)
        {
            ordered.push(win.handle);
        }
        for win in &hub.windows {
            if open.contains(&win.id) && !ordered.iter().any(|h| h.window_id() == win.id) {
                ordered.push(win.handle);
            }
        }
        ordered
    }

    /// Defers a [`HubBroadcast`] to every sibling window sharing `data_root` (excluding `source_id`).
    pub fn broadcast(
        source_id: Option<WindowId>,
        data_root: PathBuf,
        event: HubBroadcast,
        cx: &mut App,
    ) {
        let targets: Vec<WindowHandle<ShelluneView>> =
            Self::sibling_windows(source_id, &data_root, cx)
                .into_iter()
                .map(|(_, _, handle)| handle)
                .collect();
        if targets.is_empty() {
            return;
        }
        cx.defer(move |cx| {
            for handle in targets {
                let event = event.clone();
                let _ = handle.update(cx, |view, _window, cx| {
                    view.apply_hub_broadcast(event, cx);
                });
            }
        });
    }

    /// Defers `cx.notify()` on every surviving window sharing `data_root`.
    pub fn notify_all_for_root(data_root: &Path, cx: &mut App) {
        let targets: Vec<WindowHandle<ShelluneView>> = Self::windows_for_root(data_root, cx)
            .into_iter()
            .map(|(_, handle, _)| handle)
            .collect();
        if targets.is_empty() {
            return;
        }
        cx.defer(move |cx| {
            for handle in targets {
                let _ = handle.update(cx, |_view, _window, cx| cx.notify());
            }
        });
    }

    /// Defers `cx.notify()` on every sibling window sharing `data_root` (excluding `source_id`).
    pub fn notify_siblings_for_root(source_id: Option<WindowId>, data_root: &Path, cx: &mut App) {
        let targets: Vec<WindowHandle<ShelluneView>> =
            Self::sibling_windows(source_id, data_root, cx)
                .into_iter()
                .map(|(_, _, handle)| handle)
                .collect();
        if targets.is_empty() {
            return;
        }
        cx.defer(move |cx| {
            for handle in targets {
                let _ = handle.update(cx, |_view, _window, cx| cx.notify());
            }
        });
    }

    /// Locates an open window sharing `data_root` (optionally excluding `exclude`)
    /// that owns `session_id`, if any (R8).
    ///
    /// Pass `self.window_id` as `exclude` when calling from inside a window update
    /// so GPUI never attempts a re-entrant `read_with` on a window already on the stack.
    #[must_use]
    pub fn find_session_owner_for_root(
        exclude: Option<WindowId>,
        data_root: &Path,
        session_id: &str,
        cx: &App,
    ) -> Option<(WindowId, WindowHandle<ShelluneView>)> {
        let windows = Self::windows_for_root(data_root, cx);
        for (wid, handle, _) in windows {
            if exclude == Some(wid) {
                continue;
            }
            let owns = handle
                .read_with(cx, |view, _| view.owns_session_id_str(session_id))
                .unwrap_or(false);
            if owns {
                return Some((wid, handle));
            }
        }
        None
    }

    /// Dispatches one incoming [`McpBackendCall`] across all open windows sharing `data_root` (R5).
    ///
    /// * `ListSessions` aggregates open sessions and split panes from every window;
    /// * session-targeted calls search every window to find the owning session;
    /// * host, snippet, and note calls dispatch to the active (or first surviving) window.
    pub fn dispatch_mcp_backend_call(data_root: &Path, call: McpBackendCall, cx: &mut App) {
        let windows = Self::windows_for_root(data_root, cx);
        if windows.is_empty() {
            reply_mcp_error(call, mcp_window_closed_error());
            return;
        }
        let active_id = Self::approval_target_window(data_root, cx);
        let primary = active_id
            .and_then(|id| {
                windows
                    .iter()
                    .find(|(wid, _, _)| *wid == id)
                    .map(|(_, h, _)| *h)
            })
            .unwrap_or_else(|| windows[0].1);

        // Host-level MCP authorization is enforced at the hub dispatch boundary too,
        // so every window's backend path refuses unauthorized hosts and sessions before
        // touching terminal, file, monitor or connection state (R6).
        if let Err(error) = authorize_mcp_call(&windows, primary, &call, cx) {
            reply_mcp_error(call, error);
            return;
        }

        match call {
            McpBackendCall::HostAccess { reply } => {
                // Aggregate the authorization snapshot across every window sharing
                // this data root so secondary-window sessions are covered by the
                // unified MCP tools/resources/prompts guard (R6).
                let mut combined = McpHostAccess::default();
                let mut any_window = false;
                for (_, handle, _) in &windows {
                    let Ok(snapshot) = handle.read_with(cx, |view, _| view.mcp_host_access())
                    else {
                        continue;
                    };
                    any_window = true;
                    for id in snapshot.known_host_ids {
                        if !combined.known_host_ids.contains(&id) {
                            combined.known_host_ids.push(id);
                        }
                    }
                    for id in snapshot.allowed_host_ids {
                        if !combined.allowed_host_ids.contains(&id) {
                            combined.allowed_host_ids.push(id);
                        }
                    }
                    for (session_id, host_id) in snapshot.session_host_ids {
                        if !combined
                            .session_host_ids
                            .iter()
                            .any(|(known, _)| known == &session_id)
                        {
                            combined.session_host_ids.push((session_id, host_id));
                        }
                    }
                }
                if any_window {
                    let _ = reply.send(Ok(combined));
                } else {
                    let _ = reply.send(Err(mcp_window_closed_error()));
                }
            }
            McpBackendCall::ListSessions { reply } => {
                let mut combined = Vec::new();
                let multi = windows.len() > 1;
                for (wid, handle, _) in windows {
                    let is_active_window = !multi || active_id == Some(wid);
                    if let Ok(mut list) = handle.update(cx, |view, _window, cx| {
                        view.mcp_list_sessions_for_hub(is_active_window, cx)
                    }) {
                        combined.append(&mut list);
                    }
                }
                let _ = reply.send(Ok(combined));
            }
            McpBackendCall::ReadTerminalOutputWithState {
                session_id,
                max_lines,
                max_bytes,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let result = owner
                    .update(cx, |view, _window, cx| {
                        view.mcp_read_terminal_output_with_state_for_hub(
                            &session_id,
                            max_lines,
                            max_bytes,
                            cx,
                        )
                    })
                    .unwrap_or_else(|_| Err(mcp_window_closed_error()));
                let _ = reply.send(result);
            }
            McpBackendCall::ReadCommandBlocks {
                session_id,
                limit,
                max_output_bytes,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let result = owner
                    .update(cx, |view, _window, cx| {
                        view.mcp_read_command_blocks_for_hub(
                            &session_id,
                            limit,
                            max_output_bytes,
                            cx,
                        )
                    })
                    .unwrap_or_else(|_| Err(mcp_window_closed_error()));
                let _ = reply.send(result);
            }
            McpBackendCall::PreflightTerminalSessionInfo { session_id, reply } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let result = owner
                    .update(cx, |view, _window, cx| {
                        view.mcp_preflight_terminal_session_info_for_hub(&session_id, cx)
                    })
                    .unwrap_or_else(|_| Err(mcp_window_closed_error()));
                let _ = reply.send(result);
            }
            McpBackendCall::InsertTerminalText {
                session_id,
                text,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let result = owner
                    .update(cx, |view, _window, cx| {
                        view.mcp_insert_terminal_text_for_hub(&session_id, &text, cx)
                    })
                    .unwrap_or_else(|_| Err(mcp_window_closed_error()));
                let _ = reply.send(result);
            }
            McpBackendCall::ExecuteTerminalCommand {
                session_id,
                command,
                options,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let dispatched = owner.update(cx, |view, _window, cx| {
                    view.mcp_execute_terminal_command_for_hub(
                        &session_id,
                        &command,
                        options,
                        reply,
                        cx,
                    );
                });
                if dispatched.is_err() {
                    // `reply` was moved into closure; dropping it reports window-closed error.
                }
            }
            McpBackendCall::ResolveSftpTransport { session_id, reply } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let result = owner
                    .update(cx, |view, _window, cx| {
                        view.mcp_resolve_sftp_transport_for_hub(&session_id, cx)
                    })
                    .unwrap_or_else(|_| Err(mcp_window_closed_error()));
                let _ = reply.send(result);
            }
            McpBackendCall::ReadMonitorMetrics {
                session_id,
                include_per_core,
                include_disk_io,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let dispatched = owner.update(cx, |view, _window, cx| {
                    view.mcp_read_monitor_metrics_for_hub(
                        &session_id,
                        include_per_core,
                        include_disk_io,
                        reply,
                        cx,
                    );
                });
                if dispatched.is_err() {
                    // `reply` moved into closure; dropping reports window-closed error.
                }
            }
            McpBackendCall::ListMonitorProcesses {
                session_id,
                query,
                sort_by,
                limit,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let dispatched = owner.update(cx, |view, _window, cx| {
                    view.mcp_list_monitor_processes_for_hub(
                        &session_id,
                        query,
                        sort_by,
                        limit,
                        reply,
                        cx,
                    );
                });
                if dispatched.is_err() {
                    // `reply` moved into closure; dropping reports window-closed error.
                }
            }
            McpBackendCall::ListMonitorRuntime {
                session_id,
                query,
                reply,
            } => {
                let owner = find_session_owner(&windows, &session_id, cx).unwrap_or(primary);
                let dispatched = owner.update(cx, |view, _window, cx| {
                    view.mcp_list_monitor_runtime_for_hub(&session_id, query, reply, cx);
                });
                if dispatched.is_err() {
                    // `reply` moved into closure; dropping reports window-closed error.
                }
            }
            other => {
                let _ = primary.update(cx, |view, _window, cx| {
                    view.handle_mcp_backend_call_for_hub(other, cx);
                });
            }
        }
    }
}

/// Extracts the session and saved-host targets of one backend call for the hub's
/// unified MCP authorization gate (R6).
fn mcp_call_authorization_targets(call: &McpBackendCall) -> (Option<String>, Option<String>) {
    match call {
        McpBackendCall::ReadTerminalOutputWithState { session_id, .. }
        | McpBackendCall::ReadCommandBlocks { session_id, .. }
        | McpBackendCall::PreflightTerminalSessionInfo { session_id, .. }
        | McpBackendCall::InsertTerminalText { session_id, .. }
        | McpBackendCall::ExecuteTerminalCommand { session_id, .. }
        | McpBackendCall::ResolveSftpTransport { session_id, .. }
        | McpBackendCall::ReadMonitorMetrics { session_id, .. }
        | McpBackendCall::ListMonitorProcesses { session_id, .. }
        | McpBackendCall::ListMonitorRuntime { session_id, .. } => (Some(session_id.clone()), None),
        McpBackendCall::PreflightConnectHost { host_id, .. } => (None, Some(host_id.clone())),
        McpBackendCall::ConnectHost { reviewed, .. } => (None, Some(reviewed.id.clone())),
        McpBackendCall::SearchNotes { query, .. } => match &query.scope_filter {
            Some(shellune_core::NoteScope::Host { host_id }) => (None, Some(host_id.to_string())),
            _ => (None, None),
        },
        McpBackendCall::CreateNote { input, .. } => match &input.scope {
            shellune_core::NoteScope::Host { host_id } => (None, Some(host_id.to_string())),
            _ => (None, None),
        },
        McpBackendCall::HostAccess { .. }
        | McpBackendCall::ListHosts { .. }
        | McpBackendCall::ListSessions { .. }
        | McpBackendCall::GetNote { .. }
        | McpBackendCall::IsNotesEnabled { .. }
        | McpBackendCall::ListSnippets { .. }
        | McpBackendCall::PreflightNotesEnabled { .. }
        | McpBackendCall::PreflightAppendNote { .. }
        | McpBackendCall::PreflightUpdateNote { .. }
        | McpBackendCall::UpdateNote { .. }
        | McpBackendCall::AppendNote { .. } => (None, None),
    }
}

fn mcp_call_note_target(call: &McpBackendCall) -> Option<String> {
    match call {
        McpBackendCall::GetNote { note_id, .. }
        | McpBackendCall::PreflightAppendNote { note_id, .. }
        | McpBackendCall::PreflightUpdateNote { note_id, .. }
        | McpBackendCall::AppendNote { note_id, .. } => Some(note_id.clone()),
        McpBackendCall::UpdateNote { input, .. } => Some(input.note_id.clone()),
        _ => None,
    }
}

fn authorize_mcp_call(
    windows: &[(
        WindowId,
        WindowHandle<ShelluneView>,
        Option<SavedWindowBounds>,
    )],
    primary: WindowHandle<ShelluneView>,
    call: &McpBackendCall,
    cx: &App,
) -> Result<(), McpBackendError> {
    let (session_id, host_id) = mcp_call_authorization_targets(call);
    let note_id = mcp_call_note_target(call);
    if let Some(session_id) = session_id {
        let owner = find_session_owner(windows, &session_id, cx).unwrap_or(primary);
        if let Ok(Err(error)) =
            owner.read_with(cx, |view, _| view.mcp_session_authorization(&session_id))
        {
            return Err(error);
        }
    }
    if let Some(host_id) = host_id
        && let Ok(Err(error)) =
            primary.read_with(cx, |view, _| view.mcp_host_authorization(&host_id))
    {
        return Err(error);
    }
    if let Some(note_id) = note_id
        && let Ok(Err(error)) =
            primary.read_with(cx, |view, _| view.mcp_note_authorization(&note_id))
    {
        return Err(error);
    }
    Ok(())
}

fn find_session_owner(
    windows: &[(
        WindowId,
        WindowHandle<ShelluneView>,
        Option<SavedWindowBounds>,
    )],
    session_id: &str,
    cx: &App,
) -> Option<WindowHandle<ShelluneView>> {
    for (_, handle, _) in windows {
        let owns = handle
            .read_with(cx, |view, _| view.owns_session_id_str(session_id))
            .unwrap_or(false);
        if owns {
            return Some(*handle);
        }
    }
    None
}

fn mcp_window_closed_error() -> McpBackendError {
    McpBackendError::Internal {
        reason: "Shellune window closed before answering the MCP request".to_owned(),
    }
}

pub(super) fn reply_mcp_error(call: McpBackendCall, err: McpBackendError) {
    match call {
        McpBackendCall::HostAccess { reply } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ListHosts { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ListSessions { reply } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ReadTerminalOutputWithState { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ReadCommandBlocks { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::SearchNotes { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::GetNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::IsNotesEnabled { reply } => {
            let _ = reply.send(false);
        }
        McpBackendCall::ListSnippets { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::PreflightTerminalSessionInfo { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::PreflightNotesEnabled { reply } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::PreflightAppendNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::PreflightUpdateNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::InsertTerminalText { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ExecuteTerminalCommand { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::CreateNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::UpdateNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::AppendNote { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ResolveSftpTransport { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::PreflightConnectHost { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ConnectHost { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ReadMonitorMetrics { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ListMonitorProcesses { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        McpBackendCall::ListMonitorRuntime { reply, .. } => {
            let _ = reply.send(Err(err));
        }
    }
}

/// Converts GPUI [`WindowBounds`] into persisted [`SavedWindowBounds`].
#[must_use]
pub fn gpui_window_bounds_to_saved(bounds: WindowBounds) -> Option<SavedWindowBounds> {
    let (rect, maximized) = match bounds {
        WindowBounds::Windowed(rect) => (rect, false),
        WindowBounds::Maximized(rect) | WindowBounds::Fullscreen(rect) => (rect, true),
    };
    let x = f32::from(rect.origin.x).round() as i32;
    let y = f32::from(rect.origin.y).round() as i32;
    let width = f32::from(rect.size.width).round().max(1.0) as u32;
    let height = f32::from(rect.size.height).round().max(1.0) as u32;
    SavedWindowBounds::new(x, y, width, height, maximized).ok()
}

/// Clamps [`SavedWindowBounds`] onto the active display set and enforces [`MIN_WINDOW_SIZE`] (R5).
///
/// Handles negative coordinates on secondary displays, unplugged external displays (pulling
/// the window back onto the nearest surviving display), oversized windows, and windows
/// smaller than `720x480`.
#[must_use]
pub fn clamp_saved_bounds(saved: SavedWindowBounds, displays: &[Bounds<Pixels>]) -> WindowBounds {
    let mut width = (saved.width as f32).max(MIN_WINDOW_SIZE.0);
    let mut height = (saved.height as f32).max(MIN_WINDOW_SIZE.1);
    let mut x = saved.x as f32;
    let mut y = saved.y as f32;

    if let Some(display) = pick_target_display(x, y, width, height, displays) {
        let disp_left = f32::from(display.origin.x);
        let disp_top = f32::from(display.origin.y);
        let disp_w = f32::from(display.size.width).max(1.0);
        let disp_h = f32::from(display.size.height).max(1.0);

        let min_w = MIN_WINDOW_SIZE.0.min(disp_w);
        let min_h = MIN_WINDOW_SIZE.1.min(disp_h);
        width = width.clamp(min_w, disp_w);
        height = height.clamp(min_h, disp_h);

        let max_x = disp_left + (disp_w - width).max(0.0);
        let max_y = disp_top + (disp_h - height).max(0.0);
        x = x.clamp(disp_left, max_x);
        y = y.clamp(disp_top, max_y);
    }

    let rect = Bounds::new(Point::new(px(x), px(y)), size(px(width), px(height)));
    if saved.maximized {
        WindowBounds::Maximized(rect)
    } else {
        WindowBounds::Windowed(rect)
    }
}

fn pick_target_display(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    displays: &[Bounds<Pixels>],
) -> Option<Bounds<Pixels>> {
    if displays.is_empty() {
        return None;
    }
    let right = x + width;
    let bottom = y + height;

    // Prefer the display with the largest intersection area.
    let mut best_overlap = 0.0_f32;
    let mut best_display = None;
    for &disp in displays {
        let dx1 = f32::from(disp.origin.x);
        let dy1 = f32::from(disp.origin.y);
        let dx2 = dx1 + f32::from(disp.size.width);
        let dy2 = dy1 + f32::from(disp.size.height);
        let ox = (right.min(dx2) - x.max(dx1)).max(0.0);
        let oy = (bottom.min(dy2) - y.max(dy1)).max(0.0);
        let area = ox * oy;
        if area > best_overlap {
            best_overlap = area;
            best_display = Some(disp);
        }
    }
    if best_display.is_some() {
        return best_display;
    }

    // No intersection (e.g. unplugged monitor): pick the display whose center is nearest.
    let cx = x + width * 0.5;
    let cy = y + height * 0.5;
    displays.iter().copied().min_by(|a, b| {
        let da = center_distance_sq(cx, cy, *a);
        let db = center_distance_sq(cx, cy, *b);
        da.total_cmp(&db)
    })
}

fn center_distance_sq(cx: f32, cy: f32, disp: Bounds<Pixels>) -> f32 {
    let dx = f32::from(disp.origin.x) + f32::from(disp.size.width) * 0.5 - cx;
    let dy = f32::from(disp.origin.y) + f32::from(disp.size.height) * 0.5 - cy;
    dx * dx + dy * dy
}

/// Maximum first-launch logical window size on large / 4K displays (R1).
pub const MAX_INITIAL_WINDOW_SIZE: (f32, f32) = (1680.0, 1040.0);

/// Share of the primary display's logical work area used on first launch when no
/// saved window bounds exist (R1).
const INITIAL_WINDOW_WIDTH_SHARE: f32 = 0.72;
const INITIAL_WINDOW_HEIGHT_SHARE: f32 = 0.78;

/// Computes the default first-launch logical window size for the given display
/// bounds (R1).
///
/// Scales proportionally (`72% × 78%`) on QHD / 4K / Retina displays and clamps to
/// `[DEFAULT_WINDOW_SIZE (1120×720), MAX_INITIAL_WINDOW_SIZE (1680×1040)]`, while
/// fitting gracefully inside smaller displays down to [`MIN_WINDOW_SIZE`] (`720×480`).
#[must_use]
pub fn default_window_size_for_display(display: Option<Bounds<Pixels>>) -> (f32, f32) {
    let Some(display) = display else {
        return DEFAULT_WINDOW_SIZE;
    };
    let disp_w = f32::from(display.size.width);
    let disp_h = f32::from(display.size.height);
    if !disp_w.is_finite() || !disp_h.is_finite() || disp_w <= 0.0 || disp_h <= 0.0 {
        return DEFAULT_WINDOW_SIZE;
    }
    let target_w = (disp_w * INITIAL_WINDOW_WIDTH_SHARE)
        .round()
        .clamp(DEFAULT_WINDOW_SIZE.0, MAX_INITIAL_WINDOW_SIZE.0);
    let target_h = (disp_h * INITIAL_WINDOW_HEIGHT_SHARE)
        .round()
        .clamp(DEFAULT_WINDOW_SIZE.1, MAX_INITIAL_WINDOW_SIZE.1);
    let min_w = MIN_WINDOW_SIZE.0.min(disp_w);
    let min_h = MIN_WINDOW_SIZE.1.min(disp_h);
    (target_w.clamp(min_w, disp_w), target_h.clamp(min_h, disp_h))
}

/// Computes initial [`WindowBounds`] for a newly opened window: clamps `saved` onto
/// active displays when present, or centers an adaptive display-proportioned window
/// (`1120×720..1680×1040`) with an optional cascade stagger for additional windows (R1).
#[must_use]
pub fn initial_window_bounds(
    saved: Option<SavedWindowBounds>,
    stagger_index: usize,
    cx: &App,
) -> WindowBounds {
    let displays: Vec<Bounds<Pixels>> = cx
        .displays()
        .into_iter()
        .map(|display| display.bounds())
        .collect();
    if let Some(saved) = saved {
        return clamp_saved_bounds(saved, &displays);
    }
    let primary = cx
        .primary_display()
        .map(|display| display.bounds())
        .or_else(|| displays.first().copied());
    let (width, height) = default_window_size_for_display(primary);
    let mut bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    if stagger_index > 0 {
        let offset = px(((stagger_index % 6) as f32) * NEW_WINDOW_STAGGER_PX);
        bounds.origin.x += offset;
        bounds.origin.y += offset;
        if let Some(saved) = gpui_window_bounds_to_saved(WindowBounds::Windowed(bounds)) {
            return clamp_saved_bounds(saved, &displays);
        }
    }
    WindowBounds::Windowed(bounds)
}

/// Converts window-local pointer coordinates into desktop screen coordinates using the
/// source window's latest observed [`SavedWindowBounds`] origin (R5).
#[must_use]
pub fn pointer_to_screen(
    source_bounds: Option<SavedWindowBounds>,
    pointer: Point<Pixels>,
) -> Option<(f32, f32)> {
    let bounds = source_bounds?;
    Some((
        bounds.x as f32 + f32::from(pointer.x),
        bounds.y as f32 + f32::from(pointer.y),
    ))
}

/// Hit-tests a desktop screen point `(screen_x, screen_y)` against sibling window bounds
/// (excluding `source_id`), preferring `last_active` when multiple sibling windows overlap.
///
/// If `(screen_x, screen_y)` still lies inside the source window's own rectangle, returns
/// `None` so an occluded sibling window sitting behind the active source window never
/// steals a vertical tear-off drag (R5).
#[must_use]
pub fn hit_test_sibling_window(
    source_id: Option<WindowId>,
    screen_x: f32,
    screen_y: f32,
    candidates: &[(WindowId, Option<SavedWindowBounds>)],
    last_active: Option<WindowId>,
) -> Option<WindowId> {
    if let Some(src) = source_id
        && let Some((_, Some(b))) = candidates.iter().find(|(id, _)| *id == src)
    {
        let left = b.x as f32;
        let top = b.y as f32;
        let right = left + b.width as f32;
        let bottom = top + b.height as f32;
        if screen_x >= left && screen_x < right && screen_y >= top && screen_y < bottom {
            return None;
        }
    }
    let mut matched: Vec<WindowId> = candidates
        .iter()
        .filter_map(|(id, bounds)| {
            if Some(*id) == source_id {
                return None;
            }
            let b = (*bounds)?;
            let left = b.x as f32;
            let top = b.y as f32;
            let right = left + b.width as f32;
            let bottom = top + b.height as f32;
            if screen_x >= left && screen_x <= right && screen_y >= top && screen_y <= bottom {
                Some(*id)
            } else {
                None
            }
        })
        .collect();
    if matched.is_empty() {
        return None;
    }
    if let Some(active) = last_active
        && matched.contains(&active)
    {
        return Some(active);
    }
    matched.pop()
}
