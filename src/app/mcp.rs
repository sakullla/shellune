//! Device-local MCP Server controller state, GPUI `McpBackend` async bridge,
//! Vault-isolated multiplexed SFTP executors, persistent audit helpers, and
//! keyboard stop definitions (R1, R3, R7, R8, R9, R10, R11).
//!
//! This module owns the non-rendering lifecycle of Shellune's local loopback
//! MCP Server:
//! * device-local `mcp.json` persistence (`enabled` defaults to `false`,
//!   `port` defaults to `0`, `approval_timeout_secs` defaults to `120`);
//! * device-local `mcp_audit.json` persistence via [`McpAuditStore`] (0o600,
//!   up to 500 redacted records, strictly excluded from sync/backup);
//! * executor-agnostic request queue bridging the Tokio `McpServerHandle` to
//!   GPUI's main thread without blocking either runtime;
//! * shared multiplexed SFTP executors over [`SharedSshTransport::open_sftp`]
//!   with zero Vault credential access and zero `FileViews` UI mutation;
//! * non-blocking queue of live [`PendingApproval`] prompts awaiting human
//!   decision in the Shellune window;
//! * deterministic teardown on disable or controller drop so the `127.0.0.1`
//!   port is released and pending approvals are cancelled immediately.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_channel::oneshot;
use gpui::{Entity, FocusHandle, ScrollHandle};
use shellune_core::{BrowseFailure, FileKind, SecretString, join_path};
use shellune_mcp::{
    ActiveMcpSession, AppendNoteResult, BoxFuture, CreateNoteInput, ExecuteCommandOptions,
    ExecuteCommandResult, InsertTerminalResult, MAX_SFTP_LIST_LIMIT, MAX_SFTP_READ_MAX_BYTES,
    McpAuditEvent, McpAuditOutcome, McpBackend, McpBackendError, McpClientPreset,
    McpCommandBlocksResponse, McpHostSummary, McpMonitorMetricsResult, McpMonitorProcessSort,
    McpMonitorProcessesResult, McpMonitorRuntimeQuery, McpMonitorRuntimeResult, McpNoteDetail,
    McpNoteSearchResponse, McpSessionSummary, McpSftpDeleteResult, McpSftpEntry,
    McpSftpListDirResult, McpSftpReadFileResult, McpSftpRenameResult, McpSftpTransferResult,
    McpSftpWriteFileResult, McpSnippetListResponse, McpWriteRequest, PendingApproval,
    ReadableTerminalOutput, SearchNotesQuery, TerminalSessionPreflight, TokenEmbedMode,
    UpdateNoteInput, redact_sensitive_text_with_secret,
};
use shellune_ssh::SharedSshTransport;
use shellune_storage::{
    McpAuditRecord, McpAuditRecordOutcome, McpAuditStore, McpSettings, McpSettingsStore,
};
use shellune_terminal::BoundedTerminalText;
use uuid::Uuid;

use crate::app::components::DropdownState;
use crate::app::hub::SharedMcpState;
use crate::app::text_area::TextArea;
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

    #[cfg(test)]
    pub fn has_pending_for_test(&self) -> bool {
        !self.state.lock().unwrap().items.is_empty()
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

/// Only the backend can attach a preflight. Never trust a client-supplied pane identity.
pub struct ReviewedTerminalInput {
    pub request_id: Option<Uuid>,
    pub request: Option<McpWriteRequest>,
    pub text: String,
    pub preflight: TerminalSessionPreflight,
}

/// A write may be cancelled while the main thread is busy. Check before
/// routing to either a registered window or the fallback view.
pub struct QueuedMcpCall {
    call: McpBackendCall,
    request: Option<McpWriteRequest>,
}

impl QueuedMcpCall {
    pub fn into_active_call(self) -> Option<McpBackendCall> {
        if let Some(request) = self.request {
            // Resolving a handle does not start a file operation. Keep it
            // cancellable through SFTP channel setup.
            if matches!(self.call, McpBackendCall::ResolveSftpTransport { .. }) {
                if request.cancelled() {
                    return None;
                }
            } else if let Err(error) = request.begin() {
                crate::app::hub::reply_mcp_error(self.call, error);
                return None;
            }
        }
        Some(self.call)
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
    ReadTerminalOutputWithState {
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
        reply: oneshot::Sender<Result<ReadableTerminalOutput, McpBackendError>>,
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
    IsNotesEnabled {
        reply: oneshot::Sender<bool>,
    },
    ListSnippets {
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<McpSnippetListResponse, McpBackendError>>,
    },
    PreflightTerminalSessionInfo {
        session_id: String,
        reply: oneshot::Sender<Result<TerminalSessionPreflight, McpBackendError>>,
    },
    PreflightNotesEnabled {
        reply: oneshot::Sender<Result<(), McpBackendError>>,
    },
    PreflightAppendNote {
        note_id: String,
        reply: oneshot::Sender<Result<String, McpBackendError>>,
    },
    PreflightUpdateNote {
        note_id: String,
        reply: oneshot::Sender<Result<String, McpBackendError>>,
    },
    InsertTerminalText {
        session_id: String,
        text: ReviewedTerminalInput,
        reply: oneshot::Sender<Result<InsertTerminalResult, McpBackendError>>,
    },
    ExecuteTerminalCommand {
        session_id: String,
        command: ReviewedTerminalInput,
        options: ExecuteCommandOptions,
        reply: oneshot::Sender<Result<ExecuteCommandResult, McpBackendError>>,
    },
    CreateNote {
        input: CreateNoteInput,
        reply: oneshot::Sender<Result<McpNoteDetail, McpBackendError>>,
    },
    UpdateNote {
        input: UpdateNoteInput,
        reply: oneshot::Sender<Result<McpNoteDetail, McpBackendError>>,
    },
    AppendNote {
        note_id: String,
        addition: String,
        reply: oneshot::Sender<Result<AppendNoteResult, McpBackendError>>,
    },
    ResolveSftpTransport {
        session_id: String,
        reply: oneshot::Sender<
            Result<(SharedSshTransport, TerminalSessionPreflight), McpBackendError>,
        >,
    },
    PreflightConnectHost {
        host_id: String,
        reply: oneshot::Sender<Result<McpHostSummary, McpBackendError>>,
    },
    ConnectHost {
        reviewed: McpHostSummary,
        reply: oneshot::Sender<Result<McpSessionSummary, McpBackendError>>,
    },
    ReadMonitorMetrics {
        session_id: String,
        include_per_core: bool,
        include_disk_io: bool,
        reply: oneshot::Sender<Result<McpMonitorMetricsResult, McpBackendError>>,
    },
    ListMonitorProcesses {
        session_id: String,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
        reply: oneshot::Sender<Result<McpMonitorProcessesResult, McpBackendError>>,
    },
    ListMonitorRuntime {
        session_id: String,
        query: McpMonitorRuntimeQuery,
        reply: oneshot::Sender<Result<McpMonitorRuntimeResult, McpBackendError>>,
    },
}

// ---------------------------------------------------------------------------
// Shared Vault-Isolated Multiplexed SFTP Executors (R3, R7, R11)
// Used by both `GpuiMcpBackend` and `ShelluneView::internal_tool_sftp_*`.
// ---------------------------------------------------------------------------

fn sftp_kind_wire(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "file",
        FileKind::Directory => "dir",
        FileKind::Symlink => "symlink",
        FileKind::Other => "other",
    }
}

fn map_sftp_failure(
    session_id: &str,
    path_hint: Option<&str>,
    failure: BrowseFailure,
) -> McpBackendError {
    match failure {
        BrowseFailure::Unavailable { reason } | BrowseFailure::ConnectionLost { reason } => {
            McpBackendError::SftpUnavailable {
                session_id: session_id.to_owned(),
                reason,
            }
        }
        BrowseFailure::Refused { reason } => {
            let lower = reason.to_ascii_lowercase();
            if lower.contains("binary file") || lower.contains("not valid utf-8") {
                McpBackendError::BinaryFileRejected {
                    path: path_hint.unwrap_or("").to_owned(),
                }
            } else {
                McpBackendError::InvalidInput { reason }
            }
        }
        BrowseFailure::NotFound { path } => McpBackendError::InvalidInput {
            reason: format!("remote or local path '{path}' was not found"),
        },
        BrowseFailure::NotADirectory { path } => McpBackendError::InvalidInput {
            reason: format!("'{path}' is not a directory"),
        },
        BrowseFailure::AlreadyExists { path } => McpBackendError::InvalidInput {
            reason: format!("destination '{path}' already exists"),
        },
        BrowseFailure::PermissionDenied { path } => McpBackendError::Internal {
            reason: format!("permission denied accessing '{path}'"),
        },
    }
}

fn sftp_fallback_runtime() -> Result<&'static tokio::runtime::Runtime, McpBackendError> {
    static SFTP_RT: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    match SFTP_RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("shellune-internal-sftp")
            .enable_all()
            .build()
            .map_err(|error| format!("could not initialize internal SFTP runtime: {error}"))
    }) {
        Ok(rt) => Ok(rt),
        Err(reason) => Err(McpBackendError::Internal {
            reason: reason.clone(),
        }),
    }
}

/// Spawns an async SFTP operation on the ambient Tokio runtime (when called
/// from Tokio) or on the shared internal SFTP Tokio runtime (when called from
/// GPUI's executor for the built-in troubleshooting assistant) and delivers its
/// result via a `futures_channel::oneshot::Receiver`.
pub fn spawn_sftp_operation<T, Fut>(future: Fut) -> oneshot::Receiver<Result<T, McpBackendError>>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, McpBackendError>> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = tx.send(future.await);
        });
    } else {
        match sftp_fallback_runtime() {
            Ok(rt) => {
                rt.spawn(async move {
                    let _ = tx.send(future.await);
                });
            }
            Err(err) => {
                let _ = tx.send(Err(err));
            }
        }
    }
    rx
}

/// Lists remote directory entries directly over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_list_dir(
    transport: SharedSshTransport,
    session_id: String,
    path: String,
    limit: usize,
) -> Result<McpSftpListDirResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    let bounded_limit = limit.clamp(1, MAX_SFTP_LIST_LIMIT);
    let listing = client
        .list_dir(&path, bounded_limit)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    let entries = listing
        .entries
        .into_iter()
        .map(|entry| {
            let full_path = join_path(&listing.path, entry.name());
            McpSftpEntry {
                name: entry.name().to_owned(),
                path: full_path,
                kind: sftp_kind_wire(entry.kind()).to_owned(),
                size: entry.size().unwrap_or(0),
                permissions: entry.permissions(),
                modified_unix: entry.modified(),
            }
        })
        .collect();
    Ok(McpSftpListDirResult {
        session_id,
        path: listing.path,
        entries,
        total_entries: listing.total_entries,
        truncated: listing.truncated,
    })
}

/// Reads a bounded UTF-8 text file over `transport.open_sftp()`, rejecting binary
/// files and applying [`redact_sensitive_text_with_secret`] when `redact` is true (R7, R8, R11).
pub async fn exec_sftp_read_file(
    transport: SharedSshTransport,
    session_id: String,
    path: String,
    max_bytes: usize,
    active_token: Option<SecretString>,
    apply_redaction: bool,
) -> Result<McpSftpReadFileResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    let bounded_bytes = max_bytes.clamp(1, MAX_SFTP_READ_MAX_BYTES);
    let read = client
        .read_text_file(&path, bounded_bytes)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    let (content, redacted) = if apply_redaction {
        let scrubbed = redact_sensitive_text_with_secret(&read.content, active_token.as_ref());
        (scrubbed.text, scrubbed.redacted)
    } else {
        (read.content, false)
    };
    Ok(McpSftpReadFileResult {
        session_id,
        path: read.path,
        content,
        bytes_read: read.bytes_read,
        total_bytes: read.total_bytes,
        truncated: read.truncated,
        redacted,
    })
}

/// Writes UTF-8 text to a remote file over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_write_file(
    transport: SharedSshTransport,
    session_id: String,
    path: String,
    content: String,
) -> Result<McpSftpWriteFileResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    if let Some(request) = McpWriteRequest::current() {
        request.begin()?;
    }
    let written = client
        .write_text_file(&path, &content)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    Ok(McpSftpWriteFileResult {
        session_id,
        path: written.path,
        bytes_written: written.bytes_written,
        existed_before: written.existed_before,
    })
}

/// Uploads a local file to a remote path over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_upload_file(
    transport: SharedSshTransport,
    session_id: String,
    local_path: String,
    remote_path: String,
) -> Result<McpSftpTransferResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&remote_path), err))?;
    let local = PathBuf::from(&local_path);
    if let Some(request) = McpWriteRequest::current() {
        request.begin()?;
    }
    let transferred = client
        .upload_file(&local, &remote_path, true)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&remote_path), err))?;
    Ok(McpSftpTransferResult {
        session_id,
        local_path: transferred.local_path.to_string_lossy().into_owned(),
        remote_path: transferred.remote_path,
        bytes_transferred: transferred.bytes_transferred,
    })
}

/// Downloads a remote file to a local path over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_download_file(
    transport: SharedSshTransport,
    session_id: String,
    remote_path: String,
    local_path: String,
) -> Result<McpSftpTransferResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&remote_path), err))?;
    let local = PathBuf::from(&local_path);
    if let Some(request) = McpWriteRequest::current() {
        request.begin()?;
    }
    let transferred = client
        .download_file(&remote_path, &local, true)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&remote_path), err))?;
    Ok(McpSftpTransferResult {
        session_id,
        local_path: transferred.local_path.to_string_lossy().into_owned(),
        remote_path: transferred.remote_path,
        bytes_transferred: transferred.bytes_transferred,
    })
}

/// Deletes a remote file or directory over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_delete_path(
    transport: SharedSshTransport,
    session_id: String,
    path: String,
    recursive: bool,
) -> Result<McpSftpDeleteResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    if let Some(request) = McpWriteRequest::current() {
        request.begin()?;
    }
    let deleted = client
        .delete_path(&path, recursive)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&path), err))?;
    Ok(McpSftpDeleteResult {
        session_id,
        path: deleted.path,
        kind: sftp_kind_wire(deleted.kind).to_owned(),
        removed_paths: deleted.removed_paths,
    })
}

/// Renames or moves a remote path over `transport.open_sftp()` (R7, R11).
pub async fn exec_sftp_rename_path(
    transport: SharedSshTransport,
    session_id: String,
    from_path: String,
    to_path: String,
) -> Result<McpSftpRenameResult, McpBackendError> {
    let client = transport
        .open_sftp()
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&from_path), err))?;
    if let Some(request) = McpWriteRequest::current() {
        request.begin()?;
    }
    let renamed = client
        .rename_path(&from_path, &to_path, true)
        .await
        .map_err(|err| map_sftp_failure(&session_id, Some(&from_path), err))?;
    Ok(McpSftpRenameResult {
        session_id,
        from_path: renamed.from,
        to_path: renamed.to,
    })
}

/// [`McpBackend`] implementation that forwards every tool, resource, and prompt
/// request across [`McpAsyncQueue`] to the live `ShelluneView` on the GPUI main
/// thread, and runs multiplexed SFTP operations directly over
/// [`SharedSshTransport::open_sftp`] without ever accessing Vault credentials
/// or touching `FileViews` UI state (R7, R8, R11).
pub struct GpuiMcpBackend {
    queue: Arc<McpAsyncQueue<QueuedMcpCall>>,
}

impl GpuiMcpBackend {
    /// Creates a new backend bound to `queue`.
    #[must_use]
    pub fn new(queue: Arc<McpAsyncQueue<QueuedMcpCall>>) -> Self {
        Self { queue }
    }

    async fn call<T>(
        queue: Arc<McpAsyncQueue<QueuedMcpCall>>,
        build: impl FnOnce(oneshot::Sender<Result<T, McpBackendError>>) -> McpBackendCall,
    ) -> Result<T, McpBackendError> {
        let (reply, rx) = oneshot::channel();
        let request = McpWriteRequest::current();
        if !queue.push(QueuedMcpCall {
            call: build(reply),
            request: request.clone(),
        }) {
            return Err(McpBackendError::Internal {
                reason: "Shellune MCP backend is stopped".to_owned(),
            });
        }
        rx.await.unwrap_or_else(|_| {
            if request.is_some_and(|request| request.cancelled()) {
                return Err(McpBackendError::RequestCancelled);
            }
            Err(McpBackendError::Internal {
                reason: "Shellune window closed before answering the MCP request".to_owned(),
            })
        })
    }

    async fn resolve_sftp_transport(
        queue: Arc<McpAsyncQueue<QueuedMcpCall>>,
        session_id: String,
    ) -> Result<(SharedSshTransport, TerminalSessionPreflight), McpBackendError> {
        Self::call(queue, |reply| McpBackendCall::ResolveSftpTransport {
            session_id,
            reply,
        })
        .await
    }

    /// Validate the generation that supplied this exact transport before opening SFTP.
    async fn resolve_reviewed_sftp_transport(
        queue: Arc<McpAsyncQueue<QueuedMcpCall>>,
        session_id: &str,
        reviewed: Option<shellune_core::EventTag>,
    ) -> Result<SharedSshTransport, McpBackendError> {
        let (transport, live) = Self::resolve_sftp_transport(queue, session_id.to_owned()).await?;
        if McpWriteRequest::current().is_some_and(|request| request.cancelled()) {
            return Err(McpBackendError::RequestCancelled);
        }
        live.validate_reviewed_session(session_id, reviewed)?;
        Ok(transport)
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
        Box::pin(async move {
            let res = Self::call(queue, move |reply| {
                McpBackendCall::ReadTerminalOutputWithState {
                    session_id,
                    max_lines,
                    max_bytes,
                    reply,
                }
            })
            .await?;
            Ok(res.output)
        })
    }

    fn read_terminal_output_with_state(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<ReadableTerminalOutput, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ReadTerminalOutputWithState {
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

    fn is_notes_enabled(&self) -> BoxFuture<'_, bool> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let (reply, rx) = oneshot::channel();
            if !queue.push(QueuedMcpCall {
                call: McpBackendCall::IsNotesEnabled { reply },
                request: None,
            }) {
                return false;
            }
            rx.await.unwrap_or(false)
        })
    }

    fn list_snippets(
        &self,
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSnippetListResponse, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ListSnippets {
                query,
                tag,
                folder,
                limit,
                reply,
            }
        }))
    }

    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let info = Self::call(queue, |reply| {
                McpBackendCall::PreflightTerminalSessionInfo { session_id, reply }
            })
            .await?;
            Ok(info.label)
        })
    }

    fn preflight_terminal_session_info(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<TerminalSessionPreflight, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightTerminalSessionInfo { session_id, reply }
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

    fn preflight_update_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightUpdateNote { note_id, reply }
        }))
    }

    fn insert_terminal_text(
        &self,
        session_id: String,
        text: String,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>> {
        Box::pin(async move {
            let preflight = self
                .preflight_terminal_session_info(session_id.clone())
                .await?;
            self.insert_reviewed_text(session_id, text, preflight).await
        })
    }

    fn insert_reviewed_text(
        &self,
        session_id: String,
        text: String,
        preflight: TerminalSessionPreflight,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::InsertTerminalText {
                session_id,
                text: ReviewedTerminalInput {
                    text,
                    preflight,
                    request_id: None,
                    request: McpWriteRequest::current(),
                },
                reply,
            }
        }))
    }

    fn execute_terminal_command(
        &self,
        session_id: String,
        command: String,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        self.execute_terminal_command_with_options(
            session_id,
            command,
            ExecuteCommandOptions::default(),
        )
    }

    fn execute_terminal_command_with_options(
        &self,
        session_id: String,
        command: String,
        options: ExecuteCommandOptions,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        Box::pin(async move {
            let preflight = self
                .preflight_terminal_session_info(session_id.clone())
                .await?;
            self.execute_reviewed_command(session_id, command, options, preflight, Uuid::new_v4())
                .await
        })
    }

    fn execute_reviewed_command(
        &self,
        session_id: String,
        command: String,
        options: ExecuteCommandOptions,
        preflight: TerminalSessionPreflight,
        request_id: Uuid,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ExecuteTerminalCommand {
                session_id,
                command: ReviewedTerminalInput {
                    request_id: Some(request_id),
                    request: McpWriteRequest::current(),
                    text: command,
                    preflight,
                },
                options,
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

    fn update_note(
        &self,
        input: UpdateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::UpdateNote {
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

    fn preflight_sftp_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        Box::pin(async move { Ok(self.preflight_sftp_target(session_id).await?.label) })
    }

    fn preflight_sftp_target(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<TerminalSessionPreflight, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let (_, target) = Self::resolve_sftp_transport(queue, session_id).await?;
            Ok(target)
        })
    }

    fn sftp_list_dir(
        &self,
        session_id: String,
        path: String,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSftpListDirResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let (transport, _) = Self::resolve_sftp_transport(queue, session_id.clone()).await?;
            exec_sftp_list_dir(transport, session_id, path, limit).await
        })
    }

    fn sftp_read_file(
        &self,
        session_id: String,
        path: String,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<McpSftpReadFileResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let (transport, _) = Self::resolve_sftp_transport(queue, session_id.clone()).await?;
            // `crates/mcp/src/tools.rs` applies shared redaction with the live server token.
            exec_sftp_read_file(transport, session_id, path, max_bytes, None, false).await
        })
    }

    fn sftp_write_file(
        &self,
        session_id: String,
        reviewed: Option<shellune_core::EventTag>,
        path: String,
        content: String,
    ) -> BoxFuture<'_, Result<McpSftpWriteFileResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let transport =
                Self::resolve_reviewed_sftp_transport(queue, &session_id, reviewed).await?;
            exec_sftp_write_file(transport, session_id, path, content).await
        })
    }

    fn sftp_upload_file(
        &self,
        session_id: String,
        reviewed: Option<shellune_core::EventTag>,
        local_path: String,
        remote_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let transport =
                Self::resolve_reviewed_sftp_transport(queue, &session_id, reviewed).await?;
            exec_sftp_upload_file(transport, session_id, local_path, remote_path).await
        })
    }

    fn sftp_download_file(
        &self,
        session_id: String,
        reviewed: Option<shellune_core::EventTag>,
        remote_path: String,
        local_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let transport =
                Self::resolve_reviewed_sftp_transport(queue, &session_id, reviewed).await?;
            exec_sftp_download_file(transport, session_id, remote_path, local_path).await
        })
    }

    fn sftp_delete_path(
        &self,
        session_id: String,
        reviewed: Option<shellune_core::EventTag>,
        path: String,
        recursive: bool,
    ) -> BoxFuture<'_, Result<McpSftpDeleteResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let transport =
                Self::resolve_reviewed_sftp_transport(queue, &session_id, reviewed).await?;
            exec_sftp_delete_path(transport, session_id, path, recursive).await
        })
    }

    fn sftp_rename_path(
        &self,
        session_id: String,
        reviewed: Option<shellune_core::EventTag>,
        from_path: String,
        to_path: String,
    ) -> BoxFuture<'_, Result<McpSftpRenameResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(async move {
            let transport =
                Self::resolve_reviewed_sftp_transport(queue, &session_id, reviewed).await?;
            exec_sftp_rename_path(transport, session_id, from_path, to_path).await
        })
    }

    fn preflight_connect_host(
        &self,
        host_id: String,
    ) -> BoxFuture<'_, Result<McpHostSummary, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| {
            McpBackendCall::PreflightConnectHost { host_id, reply }
        }))
    }

    fn connect_host(
        &self,
        reviewed: McpHostSummary,
    ) -> BoxFuture<'_, Result<McpSessionSummary, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, |reply| McpBackendCall::ConnectHost {
            reviewed,
            reply,
        }))
    }

    fn read_monitor_metrics(
        &self,
        session_id: String,
        include_per_core: bool,
        include_disk_io: bool,
    ) -> BoxFuture<'_, Result<McpMonitorMetricsResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ReadMonitorMetrics {
                session_id,
                include_per_core,
                include_disk_io,
                reply,
            }
        }))
    }

    fn list_monitor_processes(
        &self,
        session_id: String,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpMonitorProcessesResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ListMonitorProcesses {
                session_id,
                query,
                sort_by,
                limit,
                reply,
            }
        }))
    }

    fn list_monitor_runtime(
        &self,
        session_id: String,
        query: McpMonitorRuntimeQuery,
    ) -> BoxFuture<'_, Result<McpMonitorRuntimeResult, McpBackendError>> {
        let queue = Arc::clone(&self.queue);
        Box::pin(Self::call(queue, move |reply| {
            McpBackendCall::ListMonitorRuntime {
                session_id,
                query,
                reply,
            }
        }))
    }
}

/// How many decided, cancelled or expired approval IDs the window remembers, so a
/// second press or a late callback for one of them is answered once and then ignored.
pub const SETTLED_APPROVAL_MEMORY: usize = 64;

/// Maximum number of secret-free, device-local MCP tool-call audit records kept
/// in memory and persisted in `mcp_audit.json` (R7, R9).
pub const MAX_MCP_AUDIT_EVENTS: usize = shellune_storage::MAX_MCP_AUDIT_EVENTS;

/// Converts a live [`McpAuditEvent`] to a storage [`McpAuditRecord`] for `mcp_audit.json`.
#[must_use]
pub fn audit_event_to_record(event: &McpAuditEvent) -> McpAuditRecord {
    let outcome = match event.outcome {
        McpAuditOutcome::ReadAllowed => McpAuditRecordOutcome::ReadAllowed,
        McpAuditOutcome::Approved => McpAuditRecordOutcome::Approved,
        McpAuditOutcome::Denied => McpAuditRecordOutcome::Denied,
        McpAuditOutcome::TimedOut => McpAuditRecordOutcome::TimedOut,
        McpAuditOutcome::Cancelled => McpAuditRecordOutcome::Cancelled,
        McpAuditOutcome::Failed => McpAuditRecordOutcome::Failed,
        McpAuditOutcome::Submitted => McpAuditRecordOutcome::Submitted,
        McpAuditOutcome::PolicySubmitted => McpAuditRecordOutcome::PolicySubmitted,
        McpAuditOutcome::CommandTimedOut => McpAuditRecordOutcome::CommandTimedOut,
        McpAuditOutcome::CommandWaitCancelled => McpAuditRecordOutcome::CommandWaitCancelled,
        McpAuditOutcome::CommandUnknown => McpAuditRecordOutcome::CommandUnknown,
        McpAuditOutcome::CommandSucceeded => McpAuditRecordOutcome::CommandSucceeded,
        McpAuditOutcome::PolicyCommandSucceeded => McpAuditRecordOutcome::PolicyCommandSucceeded,
        McpAuditOutcome::PolicyApproved => McpAuditRecordOutcome::PolicyApproved,
    };
    McpAuditRecord {
        id: event.id.to_string(),
        timestamp_unix: event.timestamp_unix,
        caller: event.caller.clone(),
        tool_name: event.tool_name.clone(),
        target_summary: event.target_summary.clone(),
        outcome,
        duration_ms: event.duration_ms,
        error_summary: event.error_summary.clone(),
        high_risk: event.high_risk,
    }
}

/// Converts a persisted [`McpAuditRecord`] from `mcp_audit.json` back into an [`McpAuditEvent`].
#[must_use]
pub fn audit_record_to_event(record: &McpAuditRecord) -> McpAuditEvent {
    let outcome = match record.outcome {
        McpAuditRecordOutcome::ReadAllowed => McpAuditOutcome::ReadAllowed,
        McpAuditRecordOutcome::Approved => McpAuditOutcome::Approved,
        McpAuditRecordOutcome::Denied => McpAuditOutcome::Denied,
        McpAuditRecordOutcome::TimedOut => McpAuditOutcome::TimedOut,
        McpAuditRecordOutcome::Cancelled => McpAuditOutcome::Cancelled,
        McpAuditRecordOutcome::Failed => McpAuditOutcome::Failed,
        McpAuditRecordOutcome::Submitted => McpAuditOutcome::Submitted,
        McpAuditRecordOutcome::PolicySubmitted => McpAuditOutcome::PolicySubmitted,
        McpAuditRecordOutcome::CommandTimedOut => McpAuditOutcome::CommandTimedOut,
        McpAuditRecordOutcome::CommandWaitCancelled => McpAuditOutcome::CommandWaitCancelled,
        McpAuditRecordOutcome::CommandUnknown => McpAuditOutcome::CommandUnknown,
        McpAuditRecordOutcome::CommandSucceeded => McpAuditOutcome::CommandSucceeded,
        McpAuditRecordOutcome::PolicyCommandSucceeded => McpAuditOutcome::PolicyCommandSucceeded,
        McpAuditRecordOutcome::PolicyApproved => McpAuditOutcome::PolicyApproved,
    };
    let id = Uuid::parse_str(record.id.trim()).unwrap_or_else(|_| Uuid::new_v4());
    McpAuditEvent {
        id,
        timestamp_unix: record.timestamp_unix,
        caller: record.caller.clone(),
        tool_name: record.tool_name.clone(),
        target_summary: record.target_summary.clone(),
        outcome,
        duration_ms: record.duration_ms,
        error_summary: record.error_summary.clone(),
        high_risk: record.high_risk,
    }
}

/// Filter criteria for the Recent Activity audit list in MCP Settings (R9).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpAuditFilter {
    /// Case-insensitive substring matched against tool name, caller, target, or error summary.
    pub query: String,
    /// Optional exact outcome filter.
    pub outcome: Option<McpAuditOutcome>,
    /// When `true`, shows only events that triggered high-risk / TUI warnings.
    pub high_risk_only: bool,
}

impl McpAuditFilter {
    /// Returns whether `event` matches all active filter predicates.
    #[must_use]
    pub fn matches(&self, event: &McpAuditEvent) -> bool {
        if self.high_risk_only && !event.high_risk {
            return false;
        }
        if let Some(expected) = self.outcome
            && event.outcome != expected
        {
            return false;
        }
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        event.tool_name.to_lowercase().contains(&needle)
            || event.caller.to_lowercase().contains(&needle)
            || event
                .target_summary
                .as_deref()
                .is_some_and(|t| t.to_lowercase().contains(&needle))
            || event
                .error_summary
                .as_deref()
                .is_some_and(|e| e.to_lowercase().contains(&needle))
    }
}

pub(super) fn outcome_wire_str(outcome: McpAuditOutcome) -> &'static str {
    match outcome {
        McpAuditOutcome::ReadAllowed => "read_allowed",
        McpAuditOutcome::Approved => "approved",
        McpAuditOutcome::Denied => "denied",
        McpAuditOutcome::TimedOut => "timed_out",
        McpAuditOutcome::Cancelled => "cancelled",
        McpAuditOutcome::Failed => "failed",
        McpAuditOutcome::Submitted => "submitted",
        McpAuditOutcome::PolicySubmitted => "policy_submitted",
        McpAuditOutcome::CommandTimedOut => "command_timed_out",
        McpAuditOutcome::CommandWaitCancelled => "command_wait_cancelled",
        McpAuditOutcome::CommandUnknown => "command_unknown",
        McpAuditOutcome::CommandSucceeded => "command_succeeded",
        McpAuditOutcome::PolicyCommandSucceeded => "policy_command_succeeded",
        McpAuditOutcome::PolicyApproved => "policy_approved",
    }
}

fn push_json_escaped(out: &mut String, raw: &str) {
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Formats redacted [`McpAuditEvent`] entries as a pretty-printed RFC 8259 JSON
/// array without requiring optional `serde_json` in default builds (R9).
#[must_use]
pub fn format_audit_events_json(events: &[McpAuditEvent]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("[\n");
    for (idx, event) in events.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str("  {\n    \"id\": ");
        push_json_escaped(&mut out, &event.id.to_string());
        let _ = write!(
            out,
            ",\n    \"timestamp_unix\": {},\n    \"caller\": ",
            event.timestamp_unix
        );
        push_json_escaped(&mut out, &event.caller);
        out.push_str(",\n    \"tool_name\": ");
        push_json_escaped(&mut out, &event.tool_name);
        out.push_str(",\n    \"target_summary\": ");
        match event.target_summary.as_deref() {
            Some(target) => push_json_escaped(&mut out, target),
            None => out.push_str("null"),
        }
        out.push_str(",\n    \"outcome\": ");
        push_json_escaped(&mut out, outcome_wire_str(event.outcome));
        let _ = write!(
            out,
            ",\n    \"duration_ms\": {},\n    \"high_risk\": {},\n    \"error_summary\": ",
            event.duration_ms, event.high_risk
        );
        match event.error_summary.as_deref() {
            Some(err) => push_json_escaped(&mut out, err),
            None => out.push_str("null"),
        }
        out.push_str("\n  }");
    }
    if !events.is_empty() {
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

fn push_csv_field(out: &mut String, raw: &str) {
    let needs_quotes = raw.contains([',', '"', '\n', '\r']);
    if needs_quotes {
        out.push('"');
        for ch in raw.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(raw);
    }
}

/// Formats redacted [`McpAuditEvent`] entries as an RFC 4180 CSV document (R9).
#[must_use]
pub fn format_audit_events_csv(events: &[McpAuditEvent]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(
        "id,timestamp_unix,caller,tool_name,target_summary,outcome,duration_ms,high_risk,error_summary\n",
    );
    for event in events {
        push_csv_field(&mut out, &event.id.to_string());
        let _ = write!(out, ",{},", event.timestamp_unix);
        push_csv_field(&mut out, &event.caller);
        out.push(',');
        push_csv_field(&mut out, &event.tool_name);
        out.push(',');
        push_csv_field(&mut out, event.target_summary.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_field(&mut out, outcome_wire_str(event.outcome));
        let _ = write!(out, ",{},{},", event.duration_ms, event.high_risk);
        push_csv_field(&mut out, event.error_summary.as_deref().unwrap_or(""));
        out.push('\n');
    }
    out
}

/// Resolves the best binary path for `shellune mcp-stdio` snippets and reports
/// whether the resolved path points inside an ephemeral Linux AppImage FUSE
/// mount (`/tmp/.mount_*`) (R9).
///
/// Prefers `appimage` (`$APPIMAGE`) when set and non-empty so Linux AppImage
/// users automatically get their stable `.AppImage` path instead of the
/// ephemeral `/tmp/.mount_*` path.
#[must_use]
pub fn resolve_stdio_binary_path(
    appimage: Option<&str>,
    current_exe: Option<&str>,
) -> (String, bool) {
    let chosen = appimage
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| current_exe.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("shellune")
        .to_owned();
    let is_ephemeral_mount = chosen.starts_with("/tmp/.mount_");
    (chosen, is_ephemeral_mount)
}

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

/// Keep name and version separate, as a client name may itself contain a space
/// followed by another client's version.
pub type McpClientKey = (String, Option<String>);

/// A connected client can move as activity changes. Track the exact target
/// across frames, including the set of sessions offered by a group action.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum McpClientAction {
    Toggle(McpClientKey),
    Revoke(Vec<String>),
}

/// A keyboard stop of the MCP settings page or of the approval banner, in the order
/// Tab walks them. Each stop has one focus handle for the life of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpStop {
    /// The start/stop switch at the head of the page.
    Enabled,
    /// Retry an enabled listener that could not start.
    Retry,
    /// Open the port editor from a failed start.
    ChangePort,
    /// Copy the loopback endpoint URL.
    CopyUrl,
    /// Quick-fix button inside the ephemeral port 0 warning.
    PortEphemeralFix,
    /// "Custom…" beside the quick fix: opens Advanced at the port field.
    PortEphemeralCustom,
    /// The client drop-down of the connect-a-client card (ADR-3).
    ClientPicker,
    /// Generic preset transport toggle: Streamable HTTP.
    PresetGenericHttp,
    /// Generic preset transport toggle: stdio bridge.
    PresetGenericStdio,
    /// Token embed mode toggle: environment variable template.
    PresetTokenModeEnv,
    /// Token embed mode toggle: literal inline token.
    PresetTokenModeInline,
    /// Copy the active client preset configuration snippet.
    CopyPreset,
    /// Copy the token export command in environment-variable mode.
    CopyExport,
    /// Run the loopback endpoint self-test.
    TestEndpoint,
    /// One of the visible connected-client controls.
    Clients,
    /// Unfold or fold the advanced port, timeout, and token section.
    Advanced,
    /// The port field; its focus handle belongs to the text field itself.
    Port,
    /// Apply the typed port.
    PortApply,
    /// Switch to an automatic port.
    PortAuto,
    /// The approval timeout field; its focus handle belongs to the text field itself.
    Timeout,
    /// Apply the typed approval timeout.
    TimeoutApply,
    /// Reset approval timeout to default (120s).
    TimeoutDefault,
    /// Show or hide the token.
    TokenReveal,
    /// Copy the token.
    TokenCopy,
    /// Ask to rotate the token.
    TokenRotate,
    /// Keep the token.
    RotateCancel,
    /// Confirm the rotation.
    RotateConfirm,
    /// Unfold or fold the exposed tools list.
    Tools,
    /// Open AI tool permissions.
    ManagePermissions,
    /// Scroll through the exposed tools and resources.
    ToolsList,
    /// Unfold or fold the recent activity log.
    Audit,
    /// Audit search/filter text field; its focus handle belongs to the text field itself.
    AuditFilter,
    /// Move between available outcomes with the arrow keys.
    AuditOutcome,
    /// Limit results to high-risk calls.
    AuditHighRisk,
    /// Reset filters when the search matches no calls.
    AuditReset,
    /// Export filtered audit log to JSON.
    AuditExportJson,
    /// Export filtered audit log to CSV.
    AuditExportCsv,
    /// Clear the Recent Activity audit log.
    AuditClear,
    /// Keep the current activity log.
    AuditClearCancel,
    /// Clear the reviewed set of calls.
    AuditClearConfirm,
    /// Scroll through the filtered activity.
    AuditList,
    /// Previous queued approval request (banner, multi-item queue only).
    ApprovalPrev,
    /// Next queued approval request (banner, multi-item queue only).
    ApprovalNext,
    /// Clickable target session jump or note preview toggle in the banner.
    ApprovalTarget,
    /// Collapse the prompt to its title without resolving the request.
    ApprovalToggle,
    /// Toggle inline payload editing in the approval banner.
    ApprovalEdit,
    /// Reset an edited payload to its original contents.
    ApprovalReset,
    /// Copy the approval payload content.
    ApprovalCopy,
    /// Unfold or fold the long content of the displayed approval.
    ApprovalExpand,
    /// Inline payload editor text area in the approval banner.
    ApprovalEditInput,
    /// Disclose additional grant options, navigate to permissions, or explicitly grant.
    ApprovalGrants,
    ApprovalManage,
    ApprovalAlways,
    /// Optional rejection reason text field in the approval banner.
    ApprovalDenyReason,
    /// The "▾" beside Reject: its menu holds "Reject with a reason…" and, with more
    /// than one waiting, "Reject all" (ADR-4).
    ApprovalDenyMenu,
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
            Self::ApprovalPrev
                | Self::ApprovalNext
                | Self::ApprovalTarget
                | Self::ApprovalToggle
                | Self::ApprovalEdit
                | Self::ApprovalReset
                | Self::ApprovalCopy
                | Self::ApprovalExpand
                | Self::ApprovalEditInput
                | Self::ApprovalGrants
                | Self::ApprovalManage
                | Self::ApprovalAlways
                | Self::ApprovalDenyReason
                | Self::ApprovalDenyMenu
                | Self::ApprovalDeny
                | Self::ApprovalApprove
        )
    }

    /// All banner stops in declaration order.
    pub const BANNER_STOPS: &'static [Self] = &[
        Self::ApprovalPrev,
        Self::ApprovalNext,
        Self::ApprovalTarget,
        Self::ApprovalToggle,
        Self::ApprovalEdit,
        Self::ApprovalReset,
        Self::ApprovalCopy,
        Self::ApprovalExpand,
        Self::ApprovalEditInput,
        Self::ApprovalGrants,
        Self::ApprovalManage,
        Self::ApprovalAlways,
        Self::ApprovalDenyReason,
        Self::ApprovalDenyMenu,
        Self::ApprovalDeny,
        Self::ApprovalApprove,
    ];

    /// All stops in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Enabled,
        Self::Retry,
        Self::ChangePort,
        Self::CopyUrl,
        Self::PortEphemeralFix,
        Self::PortEphemeralCustom,
        Self::ClientPicker,
        Self::PresetGenericHttp,
        Self::PresetGenericStdio,
        Self::PresetTokenModeEnv,
        Self::PresetTokenModeInline,
        Self::CopyPreset,
        Self::CopyExport,
        Self::TestEndpoint,
        Self::Clients,
        Self::Advanced,
        Self::Port,
        Self::PortApply,
        Self::PortAuto,
        Self::Timeout,
        Self::TimeoutApply,
        Self::TimeoutDefault,
        Self::TokenReveal,
        Self::TokenCopy,
        Self::TokenRotate,
        Self::RotateCancel,
        Self::RotateConfirm,
        Self::Tools,
        Self::ManagePermissions,
        Self::ToolsList,
        Self::Audit,
        Self::AuditFilter,
        Self::AuditOutcome,
        Self::AuditHighRisk,
        Self::AuditReset,
        Self::AuditExportJson,
        Self::AuditExportCsv,
        Self::AuditClear,
        Self::AuditClearCancel,
        Self::AuditClearConfirm,
        Self::AuditList,
        Self::ApprovalPrev,
        Self::ApprovalNext,
        Self::ApprovalTarget,
        Self::ApprovalToggle,
        Self::ApprovalEdit,
        Self::ApprovalReset,
        Self::ApprovalCopy,
        Self::ApprovalExpand,
        Self::ApprovalEditInput,
        Self::ApprovalGrants,
        Self::ApprovalManage,
        Self::ApprovalAlways,
        Self::ApprovalDenyReason,
        Self::ApprovalDenyMenu,
        Self::ApprovalDeny,
        Self::ApprovalApprove,
    ];
}

/// Window-local controller held by `ShelluneView` pointing at the process-singleton
/// [`SharedMcpState`] hosted by [`crate::app::hub::AppHub`] (R1, R5, R7, R8, R9, R11).
///
/// Closing a single window drops its `McpController` without stopping the shared MCP
/// server; only explicit disable or closing the last window stops the loopback listener.
pub struct McpController {
    /// Device-local `mcp.json` store.
    pub store: McpSettingsStore,
    /// Device-local `mcp_audit.json` store.
    pub audit_store: McpAuditStore,
    /// Process-singleton MCP server runtime, pending approvals and audit ring buffer.
    pub shared: Rc<RefCell<SharedMcpState>>,
    /// Whether this window is allowed to open loopback sockets (false in offline capture).
    pub online: bool,
    /// Load error when `mcp.json` on disk was corrupt, newer, or rejected for secret keys.
    /// While set, saves refuse to overwrite the file on disk.
    pub read_problem: Option<String>,
    /// Whether the Bearer Token is currently revealed in this window's MCP Settings page.
    pub token_revealed: bool,
    /// 30-second auto-hide timer running only while `token_revealed` is `true` (R7).
    pub token_reveal_timer: Option<gpui::Task<()>>,
    /// Active client configuration preset tab in MCP Settings (R7, R9).
    pub client_preset: McpClientPreset,
    /// Whether the `Generic` preset tab is showing `stdio` instead of Streamable HTTP.
    pub generic_stdio: bool,
    /// Explicit token embed mode override for the current preset (`None` = preset default).
    pub token_embed_override: Option<TokenEmbedMode>,
    /// Latest loopback `Test endpoint` self-test state (R7).
    pub probe_state: McpProbeState,
    /// Monotonic generation counter invalidating stale self-test replies on stop/restart.
    pub probe_generation: u64,
    /// Port editor input field on the MCP Settings page (created once with the window).
    pub port_field: Entity<TextField>,
    /// Approval timeout editor input field on the MCP Settings page (15..=600s).
    pub timeout_field: Entity<TextField>,
    /// Recent Activity audit log filter input field.
    pub audit_filter_field: Entity<TextField>,
    /// Optional exact outcome filter selected in the Recent Activity filter bar.
    pub audit_outcome_filter: Option<McpAuditOutcome>,
    /// Whether Recent Activity shows only high-risk events.
    pub audit_high_risk_only: bool,
    /// Approval wait timeout passed to `McpServerConfig` (120s default; configurable 15..=600s).
    pub approval_timeout: Duration,
    /// Scroll handle of the Recent Activity audit list on the settings page.
    pub audit_scroll: ScrollHandle,
    /// Whether the ambient topbar MCP status popover is currently open (R7).
    pub status_popover_open: bool,
    /// Explicitly selected request in the multi-item approval queue (`None` = front).
    pub selected_approval: Option<Uuid>,
    /// Request whose `AppendNote` / `UpdateNote` target note inline read-only preview is unfolded.
    pub approval_note_preview: Option<Uuid>,
    /// Scroll handle for the inline read-only note preview inside the approval banner.
    pub approval_note_preview_scroll: ScrollHandle,
    /// The last request shown here. Scroll position and selection belong to it.
    pub approval_shown: Option<Uuid>,
    /// A body control to reveal after the banner has been laid out.
    pub reveal_approval_stop: Cell<Option<McpStop>>,
    /// The request whose long content the user unfolded; any other front request starts
    /// folded again.
    pub approval_expanded: Option<Uuid>,
    /// Request currently open in inline payload edit mode inside the approval banner (R8).
    pub approval_edit_request: Option<Uuid>,
    /// Request whose edited text is currently loaded into [`Self::approval_edit_area`].
    pub approval_edited_for: Option<Uuid>,
    /// Short-lived disclosure and confirmation are bound to the concrete request.
    pub approval_minimized: Option<Uuid>,
    pub approval_grants_open: Option<Uuid>,
    pub approval_recheck: Option<(Uuid, String)>,
    /// Multi-line inline payload editor for approval-gated operations (R8).
    pub approval_edit_area: Entity<TextArea>,
    /// Optional rejection reason text field in the approval banner (R8).
    pub approval_deny_reason_field: Entity<TextField>,
    /// Frozen countdown used only by the static capture fixture.
    #[cfg(feature = "ui-capture")]
    pub capture_approval_seconds_left: Option<u64>,
    /// Render a static client preview without ever binding a listener.
    #[cfg(feature = "ui-capture")]
    pub capture_preview: bool,
    /// Whether the inline "rotate the token?" question is open on the settings page.
    pub token_rotate_confirm: bool,
    /// Whether the advanced port, timeout, and token section is unfolded (window-local, not saved).
    pub advanced_open: bool,
    /// Scroll handle of the approval banner's details between its head and its footer.
    pub approval_body_scroll: ScrollHandle,
    /// Scroll handle of the bounded tool list on the settings page.
    pub tools_scroll: ScrollHandle,
    /// Focus handles of every [`McpStop`], made on the first draw that needs them.
    pub focus: OnceCell<Vec<FocusHandle>>,
    /// Whether Tab in the port field already walks on to the page's next stop.
    pub port_tab_wired: Cell<bool>,
    /// Whether Tab in the timeout field already walks on to the page's next stop.
    pub timeout_tab_wired: Cell<bool>,
    /// Whether Tab in the audit filter field already walks on to the page's next stop.
    pub audit_filter_tab_wired: Cell<bool>,
    /// Whether Tab in the approval banner inputs already walks on to the banner's stops.
    pub banner_inputs_tab_wired: Cell<bool>,
    /// The request the banner showed when the keyboard last arrived in it or answered
    /// in it; Approve from the keyboard acts only on that request.
    pub approval_key_front: Option<Uuid>,
    /// Set while a press on one of the banner's buttons bubbles up, so the banner's
    /// own press handler leaves the keyboard alone.
    pub banner_button_down: bool,
    /// Where the keyboard was when it was brought into the banner (F6 or a press on
    /// its surface), so leaving the banner hands it back there.
    pub banner_return: Option<FocusHandle>,
    /// The connect-a-client card's client drop-down (ADR-3).
    pub client_picker: DropdownState,
    /// The menu under Reject's "▾" in the approval card (ADR-4).
    pub deny_menu: DropdownState,
    /// The request whose rejection reason field is shown; it stays hidden until asked
    /// for from Reject's menu (ADR-4).
    pub approval_deny_reason_open: Option<Uuid>,
    /// The connected-client groups (by name and version) that are unfolded (ADR-3).
    pub clients_expanded: BTreeSet<McpClientKey>,
    pub client_action: Option<McpClientAction>,
    pub clients_scroll: ScrollHandle,
    /// Whether the exposed tools list is unfolded (window-local, not saved).
    pub tools_open: bool,
    /// Whether the recent activity log is unfolded (window-local, not saved).
    pub audit_open: bool,
    /// Snapshot of *all* entries the user was asked to clear. The ring can
    /// change without its length changing when a new call evicts an old one.
    pub audit_clear_pending: Option<Vec<Uuid>>,
    /// Whether the last left press in the window was in the approval card's content,
    /// so the shared selection, if any, is that content's: only then does drawing the
    /// content keep the selection alive (R4).
    pub approval_selection_owned: Rc<Cell<bool>>,
    /// On the next draw, bring the keyboard target into the settings viewport.
    pub reveal_settings_stop: Cell<Option<McpStop>>,
    /// Test seam: what the clipboard reads back after a copy, instead of the real read.
    #[cfg(test)]
    pub clipboard_readback: Option<Option<String>>,
    /// Test seam: the fill of the last approval card drawn and the variant of its
    /// Approve button.
    #[cfg(test)]
    pub approval_style_drawn:
        Cell<Option<(crate::app::theme::Token, crate::app::components::Variant)>>,
}

impl McpController {
    /// Loads `mcp.json` and `mcp_audit.json` safely, binding to the process-singleton
    /// [`SharedMcpState`] for this data root without starting any network listener (R1, R5, R7, R9).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn load(
        store: McpSettingsStore,
        shared: Rc<RefCell<SharedMcpState>>,
        online: bool,
        port_field: Entity<TextField>,
        timeout_field: Entity<TextField>,
        audit_filter_field: Entity<TextField>,
        approval_edit_area: Entity<TextArea>,
        approval_deny_reason_field: Entity<TextField>,
    ) -> Self {
        let audit_store = McpAuditStore::at(store.root());
        let (settings, err) = store.load_reported();
        let effective_timeout = Duration::from_secs(settings.effective_approval_timeout_secs());
        {
            let mut state = shared.borrow_mut();
            if !state.is_running() {
                state.settings = settings;
            }
            if state.audit_store.is_none() {
                state.audit_store = Some(audit_store.clone());
                let (log, audit_err) = audit_store.load_reported();
                state.audit_read_problem = audit_err.map(|error| error.to_string());
                if state.audit_events.is_empty() && !log.is_empty() {
                    for record in log.events() {
                        state.push_audit_event(audit_record_to_event(record));
                    }
                }
            }
        }
        Self {
            store,
            audit_store,
            shared,
            online,
            read_problem: err.map(|error| error.to_string()),
            token_revealed: false,
            token_reveal_timer: None,
            client_preset: McpClientPreset::ClaudeCode,
            generic_stdio: false,
            token_embed_override: None,
            probe_state: McpProbeState::Idle,
            probe_generation: 0,
            port_field,
            timeout_field,
            audit_filter_field,
            audit_outcome_filter: None,
            audit_high_risk_only: false,
            approval_timeout: effective_timeout,
            audit_scroll: ScrollHandle::new(),
            status_popover_open: false,
            selected_approval: None,
            approval_note_preview: None,
            approval_note_preview_scroll: ScrollHandle::new(),
            approval_shown: None,
            reveal_approval_stop: Cell::new(None),
            approval_expanded: None,
            approval_edit_request: None,
            approval_edited_for: None,
            approval_minimized: None,
            approval_grants_open: None,
            approval_recheck: None,
            approval_edit_area,
            approval_deny_reason_field,
            #[cfg(feature = "ui-capture")]
            capture_approval_seconds_left: None,
            #[cfg(feature = "ui-capture")]
            capture_preview: false,
            token_rotate_confirm: false,
            advanced_open: false,
            approval_body_scroll: ScrollHandle::new(),
            tools_scroll: ScrollHandle::new(),
            focus: OnceCell::new(),
            port_tab_wired: Cell::new(false),
            timeout_tab_wired: Cell::new(false),
            audit_filter_tab_wired: Cell::new(false),
            banner_inputs_tab_wired: Cell::new(false),
            approval_key_front: None,
            banner_button_down: false,
            banner_return: None,
            client_picker: DropdownState::new(),
            deny_menu: DropdownState::new(),
            approval_deny_reason_open: None,
            clients_expanded: BTreeSet::new(),
            client_action: None,
            clients_scroll: ScrollHandle::new(),
            tools_open: false,
            audit_open: false,
            audit_clear_pending: None,
            reveal_settings_stop: Cell::new(None),
            approval_selection_owned: Rc::new(Cell::new(false)),
            #[cfg(test)]
            clipboard_readback: None,
            #[cfg(test)]
            approval_style_drawn: Cell::new(None),
        }
    }

    /// Effective token embed mode for [`Self::client_preset`] (`EnvVar` by default
    /// for project-local configs `.mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`).
    #[must_use]
    pub fn effective_token_embed_mode(&self) -> TokenEmbedMode {
        self.token_embed_override
            .unwrap_or_else(|| self.client_preset.default_token_embed_mode())
    }

    /// Current device-local MCP settings from the shared state.
    #[must_use]
    pub fn settings(&self) -> McpSettings {
        self.shared.borrow().settings.clone()
    }

    /// Updates device-local MCP settings in the shared state.
    pub fn set_settings(&self, settings: McpSettings) {
        self.shared.borrow_mut().settings = settings;
    }

    /// Last operational error from the shared state.
    #[must_use]
    pub fn status_error(&self) -> Option<String> {
        self.shared.borrow().status_error.clone()
    }

    /// Sets or clears the operational error in the shared state.
    pub fn set_status_error(&self, error: Option<String>) {
        self.shared.borrow_mut().status_error = error;
    }

    /// Non-fatal keyring warning from the shared state.
    #[must_use]
    pub fn token_warning(&self) -> Option<String> {
        self.shared.borrow().token_warning.clone()
    }

    /// Sets or clears the keyring warning in the shared state.
    pub fn set_token_warning(&self, warning: Option<String>) {
        self.shared.borrow_mut().token_warning = warning;
    }

    /// Active Bearer Token from the shared state.
    #[must_use]
    pub fn token(&self) -> Option<SecretString> {
        self.shared.borrow().token.clone()
    }

    /// Updates the Bearer Token in the shared state.
    pub fn set_token(&self, token: Option<SecretString>) {
        self.shared.borrow_mut().token = token;
    }

    /// Remembers that `request_id` has been answered or has ended.
    #[cfg(test)]
    pub fn remember_settled(&self, request_id: Uuid) {
        self.shared.borrow_mut().remember_settled(request_id);
    }

    /// Whether `request_id` was already answered or ended.
    #[must_use]
    pub fn was_settled(&self, request_id: Uuid) -> bool {
        self.shared.borrow().was_settled(request_id)
    }

    /// Whether the loopback MCP Server is currently listening on `127.0.0.1`.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.shared.borrow().is_running()
    }

    /// Active Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`), when running.
    #[must_use]
    pub fn endpoint_url(&self) -> Option<String> {
        self.shared.borrow().endpoint_url()
    }

    /// Snapshot of currently connected MCP client sessions sorted by most recent activity (R9).
    #[must_use]
    pub fn active_sessions(&self) -> Vec<ActiveMcpSession> {
        self.shared.borrow().active_sessions()
    }

    /// Revokes one active MCP client session and cancels any pending approvals for it (R9).
    pub fn revoke_session(&mut self, session_id: &str) -> bool {
        let revoked = self.shared.borrow_mut().revoke_session(session_id);
        self.sync_local_approval_selection();
        revoked
    }

    /// Bound loopback port, when running.
    #[cfg(test)]
    #[must_use]
    pub fn bound_port(&self) -> Option<u16> {
        self.shared.borrow().bound_port()
    }

    /// The port the loopback listener is bound to right now, when running.
    #[must_use]
    pub fn listening_port(&self) -> Option<u16> {
        self.shared
            .borrow()
            .handle
            .as_ref()
            .map(shellune_mcp::McpServerHandle::port)
    }

    /// Appends one bounded, secret-free audit record into the device-local ring buffer.
    #[cfg(test)]
    pub fn push_audit_event(&self, event: McpAuditEvent) {
        self.shared.borrow_mut().push_audit_event(event);
    }

    /// Non-fatal `mcp_audit.json` read problem, when the file on disk was unreadable or newer (R9, R10).
    #[must_use]
    pub fn audit_read_problem(&self) -> Option<String> {
        self.shared.borrow().audit_read_problem.clone()
    }

    /// Non-fatal `mcp_audit.json` write warning, when persisting an audit change failed (R9).
    #[must_use]
    pub fn audit_write_warning(&self) -> Option<String> {
        self.shared.borrow().audit_write_warning.clone()
    }

    /// Keep the in-memory history if persistence failed. An unreadable or
    /// newer file is read-only and its independent in-memory history can still
    /// be cleared without overwriting the file.
    pub fn clear_audit_events(&self) -> bool {
        let mut shared = self.shared.borrow_mut();
        if shared.audit_read_problem.is_none() {
            if let Err(error) = self.audit_store.clear() {
                shared.audit_write_warning = Some(error.to_string());
                return false;
            }
            shared.audit_write_warning = None;
        }
        shared.clear_audit_events();
        true
    }

    pub fn audit_clear_matches(&self) -> bool {
        self.audit_clear_pending.as_ref().is_some_and(|expected| {
            !expected.is_empty()
                && self
                    .shared
                    .borrow()
                    .audit_events
                    .iter()
                    .map(|event| event.id)
                    .eq(expected.iter().copied())
        })
    }

    /// Snapshot of audit events for rendering.
    #[must_use]
    pub fn audit_events_snapshot(&self) -> Vec<McpAuditEvent> {
        self.shared.borrow().audit_events.iter().cloned().collect()
    }

    /// Number of queued pending approvals.
    #[must_use]
    pub fn pending_approval_count(&self) -> usize {
        self.shared.borrow().pending_approvals.len()
    }

    /// Whether any approval prompt is waiting.
    #[must_use]
    pub fn has_pending_approvals(&self) -> bool {
        !self.shared.borrow().pending_approvals.is_empty()
    }

    /// Invokes `f` with the `(0-based index, pending approval)` currently displayed in
    /// the approval banner, honoring [`Self::selected_approval`] or falling back to front.
    pub fn with_displayed_approval<R>(
        &self,
        f: impl FnOnce(usize, &PendingApproval, usize) -> R,
    ) -> Option<R> {
        let state = self.shared.borrow();
        let total = state.pending_approvals.len();
        if let Some(selected) = self.selected_approval
            && let Some(pos) = state
                .pending_approvals
                .iter()
                .position(|pending| pending.request_id() == selected)
        {
            return state.pending_approvals.get(pos).map(|p| f(pos, p, total));
        }
        state.pending_approvals.front().map(|p| f(0, p, total))
    }

    /// Request ID of the currently displayed approval, if any.
    #[must_use]
    pub fn displayed_approval_id(&self) -> Option<Uuid> {
        self.with_displayed_approval(|_, p, _| p.request_id())
    }

    /// Stops the process-singleton server immediately, cancels all pending approval prompts,
    /// closes the backend RPC queue, and releases the `127.0.0.1` port (R1, R7).
    pub fn stop_server(&mut self) {
        self.shared.borrow_mut().stop_server();
        self.sync_local_approval_selection();
        self.probe_state = McpProbeState::Idle;
        self.probe_generation = self.probe_generation.wrapping_add(1);
        self.status_popover_open = false;
    }

    /// Removes any queued approval prompts whose waiting MCP call has already
    /// timed out or been cancelled. Returns `true` if any item was removed.
    pub fn prune_cancelled_approvals(&mut self) -> bool {
        let pruned = self.shared.borrow_mut().prune_cancelled_approvals();
        self.sync_local_approval_selection();
        pruned
    }

    /// Drops window-local approval selection/expansion pointers for approvals no longer queued.
    pub fn forget_settled_approvals(&mut self) {
        self.shared.borrow_mut().forget_settled_approvals();
        self.sync_local_approval_selection();
    }

    pub(crate) fn sync_local_approval_selection(&mut self) {
        let state = self.shared.borrow();
        let has = |id: Uuid| {
            state
                .pending_approvals
                .iter()
                .any(|pending| pending.request_id() == id)
        };
        if self.approval_expanded.is_some_and(|id| !has(id)) {
            self.approval_expanded = None;
        }
        if self.selected_approval.is_some_and(|id| !has(id)) {
            self.selected_approval = None;
        }
        if self.approval_note_preview.is_some_and(|id| !has(id)) {
            self.approval_note_preview = None;
        }
        if self.approval_edit_request.is_some_and(|id| !has(id)) {
            self.approval_edit_request = None;
        }
        if self.approval_minimized.is_some_and(|id| !has(id)) {
            self.approval_minimized = None;
        }
        if self.approval_grants_open.is_some_and(|id| !has(id)) {
            self.approval_grants_open = None;
        }
        if self
            .approval_recheck
            .as_ref()
            .is_some_and(|(id, _)| !has(*id))
        {
            self.approval_recheck = None;
        }
        if self.approval_edited_for.is_some_and(|id| !has(id)) {
            self.approval_edited_for = None;
        }
    }
}

/// Returns a masked representation of a Bearer Token so the Settings page never
/// exposes the raw token by default.
#[must_use]
pub fn masked_token_preview(token: &SecretString) -> String {
    let raw = token.expose();
    let char_count = raw.chars().count();
    // A six-character prefix and four-character suffix would reconstruct a
    // short token. Only show them if at least eight characters stay private.
    if char_count < 18 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mask_never_reassembles_a_short_token() {
        for token in ["123456789", "1234567890", "短令牌不能用拼接来恢复"] {
            assert_eq!(masked_token_preview(&SecretString::new(token)), "••••••••");
        }
        assert_eq!(
            masked_token_preview(&SecretString::new("prefix-not-public-tail")),
            "prefix••••••••••••tail"
        );
    }

    fn sample_event(
        tool_name: &str,
        caller: &str,
        outcome: McpAuditOutcome,
        high_risk: bool,
        target: Option<&str>,
        error: Option<&str>,
    ) -> McpAuditEvent {
        McpAuditEvent {
            id: Uuid::from_u128(0x11223344_5566_7788_99aa_bbccddeeff00),
            timestamp_unix: 1_700_000_123,
            caller: caller.to_owned(),
            tool_name: tool_name.to_owned(),
            target_summary: target.map(str::to_owned),
            outcome,
            duration_ms: 42,
            error_summary: error.map(str::to_owned),
            high_risk,
        }
    }

    #[test]
    fn resolve_stdio_binary_path_prefers_appimage_and_flags_tmp_mount() {
        let (path, warn) = resolve_stdio_binary_path(
            Some("/home/ops/Shellune.AppImage"),
            Some("/tmp/.mount_ShelluXYZ/usr/bin/shellune"),
        );
        assert_eq!(path, "/home/ops/Shellune.AppImage");
        assert!(!warn);

        let (mount_path, mount_warn) =
            resolve_stdio_binary_path(None, Some("/tmp/.mount_ShelluABC/usr/bin/shellune"));
        assert_eq!(mount_path, "/tmp/.mount_ShelluABC/usr/bin/shellune");
        assert!(mount_warn);

        let (fallback, fallback_warn) = resolve_stdio_binary_path(Some("   "), None);
        assert_eq!(fallback, "shellune");
        assert!(!fallback_warn);
    }

    #[test]
    fn audit_filter_matches_tool_caller_target_outcome_and_high_risk() {
        let read = sample_event(
            "sftp_list_dir",
            "Cursor 1.0",
            McpAuditOutcome::ReadAllowed,
            false,
            Some("prod-web:/etc"),
            None,
        );
        let high = sample_event(
            "execute_terminal_command",
            "Claude Code",
            McpAuditOutcome::Cancelled,
            true,
            Some("prod-db"),
            Some("cancelled by token rotation"),
        );

        let all = McpAuditFilter::default();
        assert!(all.matches(&read));
        assert!(all.matches(&high));

        let high_only = McpAuditFilter {
            high_risk_only: true,
            ..Default::default()
        };
        assert!(!high_only.matches(&read));
        assert!(high_only.matches(&high));

        let cancelled = McpAuditFilter {
            outcome: Some(McpAuditOutcome::Cancelled),
            ..Default::default()
        };
        assert!(!cancelled.matches(&read));
        assert!(cancelled.matches(&high));

        let by_caller = McpAuditFilter {
            query: "cursor".to_owned(),
            ..Default::default()
        };
        assert!(by_caller.matches(&read));
        assert!(!by_caller.matches(&high));

        let by_target = McpAuditFilter {
            query: "prod-db".to_owned(),
            ..Default::default()
        };
        assert!(!by_target.matches(&read));
        assert!(by_target.matches(&high));
    }

    #[test]
    fn audit_json_and_csv_export_escape_quotes_commas_and_round_trip() {
        let events = vec![
            sample_event(
                "sftp_read_file",
                "Cursor, \"beta\"",
                McpAuditOutcome::ReadAllowed,
                false,
                Some("web:/etc/hosts"),
                None,
            ),
            sample_event(
                "execute_terminal_command",
                "Claude",
                McpAuditOutcome::Cancelled,
                true,
                Some("db-1"),
                Some("denied: \"unsafe\", abort"),
            ),
        ];

        let json_text = format_audit_events_json(&events);
        let parsed: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON");
        let arr = parsed.as_array().expect("JSON array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["caller"], "Cursor, \"beta\"");
        assert_eq!(arr[1]["outcome"], "cancelled");
        assert_eq!(arr[1]["high_risk"], true);
        assert_eq!(arr[1]["error_summary"], "denied: \"unsafe\", abort");

        let csv_text = format_audit_events_csv(&events);
        let lines: Vec<&str> = csv_text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "id,timestamp_unix,caller,tool_name,target_summary,outcome,duration_ms,high_risk,error_summary"
        );
        assert!(lines[1].contains("\"Cursor, \"\"beta\"\"\""));
        assert!(lines[2].contains(",cancelled,42,true,\"denied: \"\"unsafe\"\", abort\""));
    }

    #[test]
    fn audit_record_conversion_round_trips_all_outcomes() {
        for outcome in [
            McpAuditOutcome::ReadAllowed,
            McpAuditOutcome::Submitted,
            McpAuditOutcome::PolicySubmitted,
            McpAuditOutcome::CommandTimedOut,
            McpAuditOutcome::CommandWaitCancelled,
            McpAuditOutcome::CommandUnknown,
            McpAuditOutcome::CommandSucceeded,
            McpAuditOutcome::PolicyCommandSucceeded,
            McpAuditOutcome::Approved,
            McpAuditOutcome::Denied,
            McpAuditOutcome::TimedOut,
            McpAuditOutcome::Cancelled,
            McpAuditOutcome::Failed,
        ] {
            let ev = sample_event("list_hosts", "Zed", outcome, true, Some("all"), Some("err"));
            let rec = audit_event_to_record(&ev);
            let back = audit_record_to_event(&rec);
            assert_eq!(back, ev);
        }
    }

    #[test]
    fn mcp_stop_count_and_banner_order_keep_deny_before_approve() {
        assert_eq!(McpStop::ALL.len(), McpStop::COUNT);
        for (idx, stop) in McpStop::ALL.iter().enumerate() {
            assert_eq!(stop.slot(), idx);
        }
        assert_eq!(
            McpStop::BANNER_STOPS[McpStop::BANNER_STOPS.len() - 2],
            McpStop::ApprovalDeny
        );
        assert_eq!(
            McpStop::BANNER_STOPS[McpStop::BANNER_STOPS.len() - 1],
            McpStop::ApprovalApprove
        );
        for stop in McpStop::BANNER_STOPS {
            assert!(stop.in_banner());
        }
    }

    #[test]
    fn shared_mcp_state_revoke_and_cancel_all_deny_matching_pending_approvals() {
        use shellune_mcp::{
            ApprovalDecision, ApprovalGate as _, ApprovalOperation, ApprovalRequest, McpCallerInfo,
            approval_channel,
        };

        let make_pending = |session_id: &str, cmd: &str| {
            let (gate, mut rx) = approval_channel();
            let req = ApprovalRequest {
                request_id: Uuid::new_v4(),
                caller: McpCallerInfo {
                    client_name: "Cursor".to_owned(),
                    client_version: None,
                    session_id: session_id.to_owned(),
                },
                operation: ApprovalOperation::ExecuteTerminalCommand {
                    session_id: "term-1".to_owned(),
                    session_label: "prod".to_owned(),
                    command: cmd.to_owned(),
                },
                timeout_secs: 120,
            };
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("rt");
            let gate = Arc::new(gate);
            let pending = rt.block_on(async {
                let gate_clone = Arc::clone(&gate);
                let _handle = tokio::spawn(async move { gate_clone.request_approval(req).await });
                let pending = rx.recv().await.expect("pending");
                (pending, _handle)
            });
            (pending, rt)
        };

        let ((p1, h1), rt1) = make_pending("mcp-sess-1", "echo one");
        let ((p2, h2), rt2) = make_pending("mcp-sess-2", "echo two");
        let id1 = p1.request_id();
        let id2 = p2.request_id();

        let mut state = SharedMcpState::default();
        state.pending_approvals.push_back(p1);
        state.pending_approvals.push_back(p2);

        // Revoking mcp-sess-1 denies only p1 and leaves p2 queued.
        let _ = state.revoke_session("mcp-sess-1");
        assert_eq!(state.pending_approvals.len(), 1);
        assert!(state.was_settled(id1));
        assert!(!state.was_settled(id2));
        let d1 = rt1.block_on(h1).expect("join").expect("decision");
        assert!(matches!(d1, ApprovalDecision::Denied { .. }));

        // Cancelling all pending approvals (e.g. token rotation) denies p2 immediately.
        state.cancel_all_pending_approvals("token rotated");
        assert!(state.pending_approvals.is_empty());
        assert!(state.was_settled(id2));
        let d2 = rt2.block_on(h2).expect("join").expect("decision");
        assert!(matches!(
            d2,
            ApprovalDecision::Denied { reason: Some(ref r) } if r == "token rotated"
        ));
    }

    #[gpui::test]
    fn corrupt_or_newer_audit_file_records_read_problem_and_clear_preserves_disk_file(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;
        let dir = std::env::temp_dir().join(format!("shellune-mcp-audit-ro-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let audit_store = McpAuditStore::at(&dir);
        let newer_bytes = br#"{"version":99,"events":[]}"#;
        std::fs::write(audit_store.path(), newer_bytes).expect("write newer audit");

        let controller = cx.update(|app| {
            let port_field = app.new(|cx| TextField::new("0", cx));
            let timeout_field = app.new(|cx| TextField::new("120", cx));
            let audit_filter_field = app.new(|cx| TextField::new("filter", cx));
            let approval_edit_area = app.new(|cx| TextArea::new("", gpui::px(120.0), cx));
            let approval_deny_reason_field = app.new(|cx| TextField::new("reason", cx));
            McpController::load(
                McpSettingsStore::at(&dir),
                Rc::new(RefCell::new(SharedMcpState::default())),
                false,
                port_field,
                timeout_field,
                audit_filter_field,
                approval_edit_area,
                approval_deny_reason_field,
            )
        });

        assert!(
            controller.audit_read_problem().is_some(),
            "newer-version mcp_audit.json must surface a non-blocking audit_read_problem"
        );
        controller.push_audit_event(sample_event(
            "list_hosts",
            "Cursor",
            McpAuditOutcome::ReadAllowed,
            false,
            None,
            None,
        ));
        assert_eq!(controller.audit_events_snapshot().len(), 1);

        // Clearing Recent Activity clears in-memory records but MUST NOT overwrite the disk file.
        assert!(controller.clear_audit_events());
        assert!(controller.audit_events_snapshot().is_empty());
        assert_eq!(
            std::fs::read(audit_store.path()).expect("read back"),
            newer_bytes,
            "clear_audit_events must never overwrite an unreadable or newer-version mcp_audit.json"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
