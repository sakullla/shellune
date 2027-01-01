//! In-memory [`McpBackend`] double for headless protocol and integration tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use shellune_core::{ConnectionRecord, NoteBook, NoteId, SnippetBook};
use shellune_terminal::BoundedTerminalText;
use uuid::Uuid;

use crate::approval::BoxFuture;
use crate::backend::{
    AppendNoteResult, CreateNoteInput, ExecuteCommandOptions, ExecuteCommandResult,
    InsertTerminalResult, McpBackend, McpCommandBlock, McpCommandBlocksResponse, McpHostAccess,
    McpHostSummary, McpMonitorMetricsResult, McpMonitorProcessEntry, McpMonitorProcessSort,
    McpMonitorProcessesResult, McpMonitorRuntimeQuery, McpMonitorRuntimeResult, McpNoteDetail,
    McpNoteSearchResponse, McpNoteSummary, McpSessionSummary, McpSftpDeleteResult, McpSftpEntry,
    McpSftpListDirResult, McpSftpReadFileResult, McpSftpRenameResult, McpSftpTransferResult,
    McpSftpWriteFileResult, McpSnippetListResponse, McpSnippetSummary, ReadableTerminalOutput,
    SearchNotesQuery, TerminalSessionPreflight, UpdateNoteInput, enforce_bounded_terminal_text,
    truncate_tail_utf8,
};
use crate::error::McpBackendError;

/// One mock session entry held by [`MockMcpBackend`].
#[derive(Clone, Debug)]
pub struct MockSession {
    /// Public session summary returned by `list_sessions`.
    pub summary: McpSessionSummary,
    /// Full simulated scrollback text (used to produce [`BoundedTerminalText`]).
    pub scrollback: String,
    /// Simulated OSC 133/633 command blocks.
    pub blocks: Vec<McpCommandBlock>,
    /// Draft text inserted via approved `insert_terminal_text`.
    pub inserted_texts: Vec<String>,
    /// Commands submitted via approved `execute_terminal_command`.
    pub executed_commands: Vec<String>,
    /// Simulated remote SFTP files keyed by remote path (only active on live SSH sessions).
    pub sftp_files: HashMap<String, Vec<u8>>,
    /// Optional simulated `(exit_code, output)` returned when `wait_for_completion` is `true`.
    pub wait_completion_reply: Option<(i32, String)>,
}

/// Shared mutable state inside [`MockMcpBackend`].
#[derive(Debug)]
pub struct MockBackendState {
    /// Saved hosts/connections (automatically desensitized on read).
    pub hosts: Vec<ConnectionRecord>,
    /// Open or closed sessions keyed by `session_id`.
    pub sessions: HashMap<String, MockSession>,
    /// Runbook notes book.
    pub notes: NoteBook,
    /// Saved shortcut command snippets.
    pub snippets: SnippetBook,
    /// Whether the Runbook Notes module is currently enabled (R1, R8).
    pub notes_enabled: bool,
    /// Host IDs opened via approved `connect_host`.
    pub connected_host_ids: Vec<String>,
    /// Simulated monitor resource metrics keyed by `session_id` (R5).
    pub monitor_metrics: HashMap<String, McpMonitorMetricsResult>,
    /// Simulated monitor process lists keyed by `session_id` (R5).
    pub monitor_processes: HashMap<String, (u64, Vec<McpMonitorProcessEntry>)>,
    /// Simulated monitor runtime state (containers/ports/services) keyed by `session_id` (R5).
    pub monitor_runtime: HashMap<String, McpMonitorRuntimeResult>,
    #[cfg(test)]
    pub(crate) pending_delete: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
}

impl Default for MockBackendState {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            sessions: HashMap::new(),
            notes: NoteBook::new(),
            snippets: SnippetBook::new(),
            notes_enabled: true,
            connected_host_ids: Vec::new(),
            monitor_metrics: HashMap::new(),
            monitor_processes: HashMap::new(),
            monitor_runtime: HashMap::new(),
            #[cfg(test)]
            pending_delete: None,
        }
    }
}

/// Thread-safe in-memory [`McpBackend`] implementation for tests.
#[derive(Clone, Debug, Default)]
pub struct MockMcpBackend {
    state: Arc<Mutex<MockBackendState>>,
}

impl MockMcpBackend {
    /// Creates an empty mock backend with Notes enabled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquires the inner state lock for inspection or test mutation.
    pub fn state(&self) -> std::sync::MutexGuard<'_, MockBackendState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Enables or disables the Runbook Notes module dynamically.
    pub fn set_notes_enabled(&self, enabled: bool) {
        self.state().notes_enabled = enabled;
    }

    /// Adds a saved connection record.
    pub fn add_host(&self, record: ConnectionRecord) {
        self.state().hosts.push(record);
    }

    /// Inserts or replaces a mock session.
    pub fn add_session(&self, session: MockSession) {
        let id = session.summary.session_id.clone();
        self.state().sessions.insert(id, session);
    }

    /// Marks an existing session as closed (`is_live = false`).
    pub fn close_session(&self, session_id: &str) {
        if let Some(session) = self.state().sessions.get_mut(session_id) {
            session.summary.is_live = false;
        }
    }

    /// Toggles alternate-screen TUI mode on an existing session.
    pub fn set_alternate_screen(&self, session_id: &str, active: bool) {
        if let Some(session) = self.state().sessions.get_mut(session_id) {
            session.summary.is_alternate_screen = active;
        }
    }

    /// Installs simulated `read_monitor_metrics` data for `session_id` (R5).
    pub fn set_monitor_metrics(
        &self,
        session_id: impl Into<String>,
        metrics: McpMonitorMetricsResult,
    ) {
        self.state()
            .monitor_metrics
            .insert(session_id.into(), metrics);
    }

    /// Installs simulated `list_monitor_processes` data for `session_id` (R5).
    pub fn set_monitor_processes(
        &self,
        session_id: impl Into<String>,
        captured_at_ms: u64,
        processes: Vec<McpMonitorProcessEntry>,
    ) {
        self.state()
            .monitor_processes
            .insert(session_id.into(), (captured_at_ms, processes));
    }

    /// Installs simulated `list_monitor_runtime` data for `session_id` (R5).
    pub fn set_monitor_runtime(
        &self,
        session_id: impl Into<String>,
        runtime: McpMonitorRuntimeResult,
    ) {
        self.state()
            .monitor_runtime
            .insert(session_id.into(), runtime);
    }
}

fn mock_identifier_matches(left: &str, right: &str) -> bool {
    let left = left.trim();
    let right = right.trim();
    if let (Ok(left_uuid), Ok(right_uuid)) = (Uuid::parse_str(left), Uuid::parse_str(right)) {
        return left_uuid == right_uuid;
    }
    left.eq_ignore_ascii_case(right)
}

fn mock_host_allowed(state: &MockBackendState, host_id: &str) -> bool {
    state
        .hosts
        .iter()
        .any(|host| host.allow_mcp() && mock_identifier_matches(&host.id().to_string(), host_id))
}

fn mock_note_scope_check(
    state: &MockBackendState,
    scope: &shellune_core::NoteScope,
) -> Result<(), McpBackendError> {
    let shellune_core::NoteScope::Host { host_id } = scope else {
        return Ok(());
    };
    let host_id = host_id.to_string();
    if mock_host_allowed(state, &host_id) {
        Ok(())
    } else {
        Err(McpBackendError::HostNotAuthorized {
            host_id,
            session_id: None,
        })
    }
}

fn mock_host_for_review(
    state: &MockBackendState,
    host_id: String,
) -> Result<McpHostSummary, McpBackendError> {
    let record = state
        .hosts
        .iter()
        .find(|host| host.id().to_string() == host_id)
        .ok_or(McpBackendError::HostNotFound { host_id })?;
    McpHostSummary::for_review(record, |id| {
        state.hosts.iter().find(|host| host.id() == id).cloned()
    })
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn require_live_ssh_session<'a>(
    sessions: &'a HashMap<String, MockSession>,
    session_id: &str,
) -> Result<&'a MockSession, McpBackendError> {
    let Some(session) = sessions.get(session_id) else {
        return Err(McpBackendError::SessionNotFound {
            session_id: session_id.to_owned(),
        });
    };
    if session.summary.protocol != "ssh" {
        return Err(McpBackendError::SftpUnavailable {
            session_id: session_id.to_owned(),
            reason: format!(
                "session protocol '{}' does not support SFTP",
                session.summary.protocol
            ),
        });
    }
    if !session.summary.is_live {
        return Err(McpBackendError::SessionClosed {
            session_id: session_id.to_owned(),
        });
    }
    Ok(session)
}

fn require_live_ssh_session_mut<'a>(
    sessions: &'a mut HashMap<String, MockSession>,
    session_id: &str,
) -> Result<&'a mut MockSession, McpBackendError> {
    let Some(session) = sessions.get_mut(session_id) else {
        return Err(McpBackendError::SessionNotFound {
            session_id: session_id.to_owned(),
        });
    };
    if session.summary.protocol != "ssh" {
        return Err(McpBackendError::SftpUnavailable {
            session_id: session_id.to_owned(),
            reason: format!(
                "session protocol '{}' does not support SFTP",
                session.summary.protocol
            ),
        });
    }
    if !session.summary.is_live {
        return Err(McpBackendError::SessionClosed {
            session_id: session_id.to_owned(),
        });
    }
    Ok(session)
}

fn normalize_mock_dir(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "." || trimmed == "/" || trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.trim_end_matches('/').to_owned()
    }
}

impl McpBackend for MockMcpBackend {
    fn host_access(&self) -> BoxFuture<'_, Result<McpHostAccess, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let known_host_ids = guard
                .hosts
                .iter()
                .map(|host| host.id().to_string())
                .collect();
            let allowed_host_ids = guard
                .hosts
                .iter()
                .filter(|host| host.allow_mcp())
                .map(|host| host.id().to_string())
                .collect();
            let session_host_ids = guard
                .sessions
                .values()
                .filter_map(|session| {
                    session
                        .summary
                        .host_id
                        .clone()
                        .map(|host| (session.summary.session_id.clone(), host))
                })
                .collect();
            Ok(McpHostAccess {
                known_host_ids,
                allowed_host_ids,
                session_host_ids,
            })
        })
    }

    fn list_hosts(
        &self,
        query: Option<String>,
        group: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<McpHostSummary>, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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

            let hosts = guard
                .hosts
                .iter()
                .filter(|host| host.allow_mcp())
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
                .collect();
            Ok(hosts)
        })
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<McpSessionSummary>, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut list: Vec<McpSessionSummary> = guard
                .sessions
                .values()
                .map(|session| session.summary.clone())
                .filter(|summary| {
                    summary
                        .host_id
                        .as_deref()
                        .is_none_or(|host_id| mock_host_allowed(&guard, host_id))
                })
                .collect();
            list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
            Ok(list)
        })
    }

    fn read_terminal_output(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<BoundedTerminalText, McpBackendError>> {
        Box::pin(async move {
            let readable = self
                .read_terminal_output_with_state(session_id, max_lines, max_bytes)
                .await?;
            Ok(readable.output)
        })
    }

    fn read_terminal_output_with_state(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<ReadableTerminalOutput, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !session.summary.supports_terminal_io {
                return Err(McpBackendError::SessionNotTerminal { session_id });
            }
            let total_lines = if session.scrollback.is_empty() {
                0
            } else {
                session.scrollback.split('\n').count()
            };
            let raw = BoundedTerminalText {
                text: session.scrollback.clone(),
                lines_returned: total_lines,
                total_lines,
                truncated: false,
            };
            Ok(ReadableTerminalOutput {
                output: enforce_bounded_terminal_text(raw, max_lines, max_bytes),
                is_live: session.summary.is_live,
            })
        })
    }

    fn read_command_blocks(
        &self,
        session_id: String,
        limit: usize,
        max_output_bytes: usize,
    ) -> BoxFuture<'_, Result<McpCommandBlocksResponse, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !session.summary.supports_terminal_io {
                return Err(McpBackendError::SessionNotTerminal { session_id });
            }
            let total_blocks = session.blocks.len();
            let truncated = total_blocks > limit;
            let start = total_blocks.saturating_sub(limit);
            let blocks = session.blocks[start..]
                .iter()
                .map(|block| {
                    let (sliced, clipped) = truncate_tail_utf8(&block.output, max_output_bytes);
                    McpCommandBlock {
                        output: sliced.to_owned(),
                        output_truncated: block.output_truncated || clipped,
                        ..block.clone()
                    }
                })
                .collect();
            Ok(McpCommandBlocksResponse {
                session_id,
                blocks,
                total_blocks,
                truncated,
                redacted: false,
                is_live: Some(session.summary.is_live),
            })
        })
    }

    fn search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> BoxFuture<'_, Result<McpNoteSearchResponse, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            let matched: Vec<_> = guard
                .notes
                .search(
                    &query.query,
                    query.tag.as_deref(),
                    query.scope_filter.as_ref(),
                )
                .into_iter()
                .filter(|note| mock_note_scope_check(&guard, note.scope()).is_ok())
                .collect();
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
        })
    }

    fn get_note(&self, note_id: String) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            let Ok(uuid) = Uuid::parse_str(note_id.trim()) else {
                return Err(McpBackendError::NoteNotFound { note_id });
            };
            let id = NoteId::from_uuid(uuid);
            let Some(note) = guard.notes.get(id) else {
                return Err(McpBackendError::NoteNotFound { note_id });
            };
            mock_note_scope_check(&guard, note.scope())?;
            Ok(McpNoteDetail::from_note(note))
        })
    }

    fn list_snippets(
        &self,
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSnippetListResponse, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let q = query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let t = tag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let f = folder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);

            let matched: Vec<McpSnippetSummary> = guard
                .snippets
                .snippets()
                .iter()
                .map(McpSnippetSummary::from_snippet)
                .filter(|s| {
                    t.as_ref()
                        .is_none_or(|needle| s.tags.iter().any(|tag| tag.to_lowercase() == *needle))
                })
                .filter(|s| {
                    f.as_ref().is_none_or(|needle| {
                        s.folder
                            .as_deref()
                            .is_some_and(|fld| fld.to_lowercase().starts_with(needle))
                    })
                })
                .filter(|s| {
                    q.as_ref().is_none_or(|needle| {
                        s.name.to_lowercase().contains(needle)
                            || s.body.to_lowercase().contains(needle)
                            || s.tags.iter().any(|tag| tag.to_lowercase().contains(needle))
                            || s.folder
                                .as_deref()
                                .is_some_and(|fld| fld.to_lowercase().contains(needle))
                    })
                })
                .collect();

            let total_matched = matched.len();
            let truncated = total_matched > limit;
            let snippets = matched.into_iter().take(limit).collect();
            Ok(McpSnippetListResponse {
                snippets,
                total_matched,
                truncated,
            })
        })
    }

    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        Box::pin(async move {
            let info = self.preflight_terminal_session_info(session_id).await?;
            Ok(info.label)
        })
    }

    fn preflight_terminal_session_info(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<TerminalSessionPreflight, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !session.summary.supports_terminal_io {
                return Err(McpBackendError::SessionNotTerminal { session_id });
            }
            if !session.summary.is_live {
                return Err(McpBackendError::SessionClosed { session_id });
            }
            Ok(TerminalSessionPreflight {
                input_revision: 0,
                session_tag: None,
                label: session.summary.title.clone(),
                is_alternate_screen: session.summary.is_alternate_screen,
            })
        })
    }

    fn preflight_notes_enabled(&self) -> BoxFuture<'_, Result<(), McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            Ok(())
        })
    }

    fn preflight_append_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            let Ok(uuid) = Uuid::parse_str(note_id.trim()) else {
                return Err(McpBackendError::NoteNotFound { note_id });
            };
            let Some(note) = guard.notes.get(NoteId::from_uuid(uuid)) else {
                return Err(McpBackendError::NoteNotFound { note_id });
            };
            mock_note_scope_check(&guard, note.scope())?;
            Ok(note.title().to_owned())
        })
    }

    fn insert_terminal_text(
        &self,
        session_id: String,
        text: String,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get_mut(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !session.summary.supports_terminal_io {
                return Err(McpBackendError::SessionNotTerminal { session_id });
            }
            if !session.summary.is_live {
                return Err(McpBackendError::SessionClosed { session_id });
            }
            let inserted_bytes = text.len();
            session.inserted_texts.push(text);
            Ok(InsertTerminalResult {
                session_id,
                inserted_bytes,
                executed: false,
            })
        })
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
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get_mut(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !session.summary.supports_terminal_io {
                return Err(McpBackendError::SessionNotTerminal { session_id });
            }
            if !session.summary.is_live {
                return Err(McpBackendError::SessionClosed { session_id });
            }
            session.executed_commands.push(command.clone());

            let mut result = ExecuteCommandResult::submitted(
                session_id,
                command,
                "Use read_terminal_output or read_command_blocks to inspect output.",
            );
            if options.wait_for_completion {
                if let Some((exit_code, output)) = session.wait_completion_reply.clone() {
                    result.completed = Some(true);
                    result.exit_code = Some(exit_code);
                    result.output = Some(output);
                    result.output_truncated = Some(false);
                    result.completion_source = Some("command_block".to_owned());
                    result.timed_out = Some(false);
                    result.duration_ms = Some(15);
                } else {
                    result.completed = Some(true);
                    result.output = Some(session.scrollback.clone());
                    result.output_truncated = Some(false);
                    result.completion_source = Some("output_idle".to_owned());
                    result.timed_out = Some(false);
                    result.duration_ms = Some(25);
                }
            }
            Ok(result)
        })
    }

    fn create_note(
        &self,
        input: CreateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            mock_note_scope_check(&guard, &input.scope)?;
            let id = guard
                .notes
                .create(input.title, input.tags, input.scope, input.body, now_unix())
                .map_err(|problem| McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                })?;
            let note = guard
                .notes
                .get(id)
                .ok_or_else(|| McpBackendError::Internal {
                    reason: "created note disappeared".to_owned(),
                })?;
            Ok(McpNoteDetail::from_note(note))
        })
    }

    fn update_note(
        &self,
        input: UpdateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            let Ok(uuid) = Uuid::parse_str(input.note_id.trim()) else {
                return Err(McpBackendError::NoteNotFound {
                    note_id: input.note_id,
                });
            };
            let id = NoteId::from_uuid(uuid);
            let existing_scope = guard
                .notes
                .get(id)
                .ok_or_else(|| McpBackendError::NoteNotFound {
                    note_id: input.note_id.clone(),
                })?
                .scope()
                .clone();
            mock_note_scope_check(&guard, &existing_scope)?;
            guard
                .notes
                .update(
                    id,
                    input.title,
                    input.tags,
                    existing_scope,
                    input.body,
                    now_unix(),
                )
                .map_err(|problem| match problem {
                    shellune_core::NoteProblem::Unknown { .. } => McpBackendError::NoteNotFound {
                        note_id: input.note_id.clone(),
                    },
                    other => McpBackendError::InvalidInput {
                        reason: other.to_string(),
                    },
                })?;
            let note = guard.notes.get(id).ok_or(McpBackendError::NoteNotFound {
                note_id: input.note_id,
            })?;
            Ok(McpNoteDetail::from_note(note))
        })
    }

    fn append_note(
        &self,
        note_id: String,
        addition: String,
    ) -> BoxFuture<'_, Result<AppendNoteResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.notes_enabled {
                return Err(McpBackendError::NotesDisabled);
            }
            let Ok(uuid) = Uuid::parse_str(note_id.trim()) else {
                return Err(McpBackendError::NoteNotFound { note_id });
            };
            let id = NoteId::from_uuid(uuid);
            if let Some(note) = guard.notes.get(id) {
                mock_note_scope_check(&guard, note.scope())?;
            }
            let appended_bytes = addition.len();
            guard.notes.append_body(id, &addition, now_unix()).map_err(
                |problem| match problem {
                    shellune_core::NoteProblem::Unknown { .. } => McpBackendError::NoteNotFound {
                        note_id: note_id.clone(),
                    },
                    other => McpBackendError::InvalidInput {
                        reason: other.to_string(),
                    },
                },
            )?;
            let title = guard
                .notes
                .get(id)
                .map(|note| note.title().to_owned())
                .unwrap_or_default();
            Ok(AppendNoteResult {
                note_id,
                title,
                appended_bytes,
            })
        })
    }

    fn preflight_sftp_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session(&guard.sessions, &session_id)?;
            Ok(session.summary.title.clone())
        })
    }

    fn sftp_list_dir(
        &self,
        session_id: String,
        path: String,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSftpListDirResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session(&guard.sessions, &session_id)?;
            let dir = normalize_mock_dir(&path);
            let prefix = if dir == "/" {
                "/".to_owned()
            } else {
                format!("{dir}/")
            };
            let mut entries: Vec<McpSftpEntry> = session
                .sftp_files
                .iter()
                .filter_map(|(file_path, bytes)| {
                    let rel = file_path.strip_prefix(&prefix)?;
                    if rel.is_empty() || rel.contains('/') {
                        return None;
                    }
                    Some(McpSftpEntry {
                        name: rel.to_owned(),
                        path: file_path.clone(),
                        kind: "file".to_owned(),
                        size: bytes.len() as u64,
                        permissions: Some(0o644),
                        modified_unix: Some(1_700_000_000),
                    })
                })
                .collect();
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            let total_entries = entries.len();
            let truncated = total_entries > limit;
            entries.truncate(limit);
            Ok(McpSftpListDirResult {
                session_id,
                path: dir,
                entries,
                total_entries,
                truncated,
            })
        })
    }

    fn sftp_read_file(
        &self,
        session_id: String,
        path: String,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<McpSftpReadFileResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session(&guard.sessions, &session_id)?;
            let Some(bytes) = session.sftp_files.get(&path) else {
                return Err(McpBackendError::Internal {
                    reason: format!("remote path '{path}' was not found"),
                });
            };
            if bytes.contains(&0) {
                return Err(McpBackendError::BinaryFileRejected { path });
            }
            let total_bytes = bytes.len() as u64;
            let truncated = bytes.len() > max_bytes;
            let slice = &bytes[..bytes.len().min(max_bytes)];
            let content = std::str::from_utf8(slice)
                .map_err(|_| McpBackendError::BinaryFileRejected { path: path.clone() })?
                .to_owned();
            let bytes_read = content.len();
            Ok(McpSftpReadFileResult {
                session_id,
                path,
                content,
                bytes_read,
                total_bytes,
                truncated,
                redacted: false,
            })
        })
    }

    fn sftp_write_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        path: String,
        content: String,
    ) -> BoxFuture<'_, Result<McpSftpWriteFileResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session_mut(&mut guard.sessions, &session_id)?;
            let bytes = content.into_bytes();
            let bytes_written = bytes.len() as u64;
            let existed_before = session.sftp_files.insert(path.clone(), bytes).is_some();
            Ok(McpSftpWriteFileResult {
                session_id,
                path,
                bytes_written,
                existed_before,
            })
        })
    }

    fn sftp_upload_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        local_path: String,
        remote_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let bytes = std::fs::read(&local_path).map_err(|err| McpBackendError::Internal {
                reason: format!("could not read local file '{local_path}': {err}"),
            })?;
            let bytes_transferred = bytes.len() as u64;
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session_mut(&mut guard.sessions, &session_id)?;
            session.sftp_files.insert(remote_path.clone(), bytes);
            Ok(McpSftpTransferResult {
                session_id,
                local_path,
                remote_path,
                bytes_transferred,
            })
        })
    }

    fn sftp_download_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        remote_path: String,
        local_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let bytes = {
                let guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let session = require_live_ssh_session(&guard.sessions, &session_id)?;
                session
                    .sftp_files
                    .get(&remote_path)
                    .cloned()
                    .ok_or_else(|| McpBackendError::Internal {
                        reason: format!("remote path '{remote_path}' was not found"),
                    })?
            };
            std::fs::write(&local_path, &bytes).map_err(|err| McpBackendError::Internal {
                reason: format!("could not write local file '{local_path}': {err}"),
            })?;
            Ok(McpSftpTransferResult {
                session_id,
                local_path,
                remote_path,
                bytes_transferred: bytes.len() as u64,
            })
        })
    }

    fn sftp_delete_path(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        path: String,
        recursive: bool,
    ) -> BoxFuture<'_, Result<McpSftpDeleteResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            #[cfg(test)]
            {
                let pending = self.state().pending_delete.take();
                if let Some((queued, ready)) = pending {
                    let _ = queued.send(());
                    let _ = ready.await;
                }
            }
            if let Some(request) = crate::McpWriteRequest::current() {
                request.begin()?;
            }
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session_mut(&mut guard.sessions, &session_id)?;
            if session.sftp_files.remove(&path).is_some() {
                return Ok(McpSftpDeleteResult {
                    session_id,
                    path: path.clone(),
                    kind: "file".to_owned(),
                    removed_paths: vec![path],
                });
            }
            if recursive {
                let prefix = format!("{}/", path.trim_end_matches('/'));
                let matching: Vec<String> = session
                    .sftp_files
                    .keys()
                    .filter(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                if !matching.is_empty() {
                    for key in &matching {
                        session.sftp_files.remove(key);
                    }
                    return Ok(McpSftpDeleteResult {
                        session_id,
                        path,
                        kind: "dir".to_owned(),
                        removed_paths: matching,
                    });
                }
            }
            Err(McpBackendError::Internal {
                reason: format!("remote path '{path}' was not found"),
            })
        })
    }

    fn sftp_rename_path(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        from_path: String,
        to_path: String,
    ) -> BoxFuture<'_, Result<McpSftpRenameResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = require_live_ssh_session_mut(&mut guard.sessions, &session_id)?;
            let Some(bytes) = session.sftp_files.remove(&from_path) else {
                return Err(McpBackendError::Internal {
                    reason: format!("remote path '{from_path}' was not found"),
                });
            };
            session.sftp_files.insert(to_path.clone(), bytes);
            Ok(McpSftpRenameResult {
                session_id,
                from_path,
                to_path,
            })
        })
    }

    fn preflight_connect_host(
        &self,
        host_id: String,
    ) -> BoxFuture<'_, Result<McpHostSummary, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mock_host_for_review(&guard, host_id)
        })
    }

    fn connect_host(
        &self,
        reviewed: McpHostSummary,
    ) -> BoxFuture<'_, Result<McpSessionSummary, McpBackendError>> {
        let host_id = reviewed.id.clone();
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let host = mock_host_for_review(&guard, host_id.clone())?;
            host.validate_reviewed_target(&reviewed)?;
            guard.connected_host_ids.push(host_id.clone());
            let new_id = format!("sess-conn-{}", guard.connected_host_ids.len());
            let summary = McpSessionSummary {
                session_id: new_id.clone(),
                pane_id: format!("pane-conn-{}", guard.connected_host_ids.len()),
                tab_id: format!("tab-conn-{}", guard.connected_host_ids.len()),
                tab_title: host.name.clone(),
                title: host.name.clone(),
                protocol: host.protocol.clone(),
                host_id: Some(host.id),
                host_name: Some(host.name),
                is_live: true,
                is_active: true,
                split_pane_count: 1,
                supports_terminal_io: matches!(
                    host.protocol.as_str(),
                    "ssh" | "serial" | "telnet" | "local"
                ),
                cwd: Some("/home/ops".to_owned()),
                is_alternate_screen: false,
            };
            guard.sessions.insert(
                new_id,
                MockSession {
                    summary: summary.clone(),
                    scrollback: "connected".to_owned(),
                    blocks: Vec::new(),
                    inserted_texts: Vec::new(),
                    executed_commands: Vec::new(),
                    sftp_files: HashMap::new(),
                    wait_completion_reply: None,
                },
            );
            Ok(summary)
        })
    }

    fn read_monitor_metrics(
        &self,
        session_id: String,
        include_per_core: bool,
        include_disk_io: bool,
    ) -> BoxFuture<'_, Result<McpMonitorMetricsResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !matches!(session.summary.protocol.as_str(), "ssh" | "local") {
                return Err(McpBackendError::UnsupportedProtocol {
                    protocol: session.summary.protocol.clone(),
                });
            }
            let Some(mut metrics) = guard.monitor_metrics.get(&session_id).cloned() else {
                return Err(McpBackendError::Internal {
                    reason: format!("no monitor metrics available for session '{session_id}'"),
                });
            };
            if !include_per_core {
                metrics.per_core_cpu.clear();
                metrics.per_core_status = None;
            }
            if !include_disk_io {
                metrics.disk_io.clear();
                metrics.disk_io_status = None;
            }
            Ok(metrics)
        })
    }

    fn list_monitor_processes(
        &self,
        session_id: String,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpMonitorProcessesResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !matches!(session.summary.protocol.as_str(), "ssh" | "local") {
                return Err(McpBackendError::UnsupportedProtocol {
                    protocol: session.summary.protocol.clone(),
                });
            }
            let Some((captured_at_ms, raw_list)) = guard.monitor_processes.get(&session_id) else {
                return Err(McpBackendError::Internal {
                    reason: format!("no monitor process list available for session '{session_id}'"),
                });
            };
            let needle = query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let mut matched: Vec<McpMonitorProcessEntry> = raw_list
                .iter()
                .filter(|proc_entry| {
                    needle.as_ref().is_none_or(|q| {
                        proc_entry.command.to_lowercase().contains(q)
                            || proc_entry.command_line.to_lowercase().contains(q)
                            || proc_entry.user.to_lowercase().contains(q)
                            || proc_entry.pid.to_string().contains(q)
                    })
                })
                .cloned()
                .collect();
            match sort_by {
                McpMonitorProcessSort::Cpu => matched.sort_by(|a, b| {
                    b.cpu_percent
                        .unwrap_or(-1.0)
                        .total_cmp(&a.cpu_percent.unwrap_or(-1.0))
                        .then_with(|| a.pid.cmp(&b.pid))
                }),
                McpMonitorProcessSort::Memory => matched.sort_by(|a, b| {
                    b.mem_percent
                        .unwrap_or(-1.0)
                        .total_cmp(&a.mem_percent.unwrap_or(-1.0))
                        .then_with(|| b.rss_kib.unwrap_or(0).cmp(&a.rss_kib.unwrap_or(0)))
                        .then_with(|| a.pid.cmp(&b.pid))
                }),
                McpMonitorProcessSort::Pid => matched.sort_by_key(|p| p.pid),
                McpMonitorProcessSort::Name => matched.sort_by(|a, b| {
                    a.command
                        .to_lowercase()
                        .cmp(&b.command.to_lowercase())
                        .then_with(|| a.pid.cmp(&b.pid))
                }),
            }
            let total_matched = matched.len();
            let truncated = total_matched > limit;
            matched.truncate(limit);
            Ok(McpMonitorProcessesResult {
                session_id,
                captured_at_ms: *captured_at_ms,
                processes: matched,
                total_matched,
                truncated,
                redacted: false,
            })
        })
    }

    fn list_monitor_runtime(
        &self,
        session_id: String,
        query: McpMonitorRuntimeQuery,
    ) -> BoxFuture<'_, Result<McpMonitorRuntimeResult, McpBackendError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get(&session_id) else {
                return Err(McpBackendError::SessionNotFound { session_id });
            };
            if !matches!(session.summary.protocol.as_str(), "ssh" | "local") {
                return Err(McpBackendError::UnsupportedProtocol {
                    protocol: session.summary.protocol.clone(),
                });
            }
            let Some(mut runtime) = guard.monitor_runtime.get(&session_id).cloned() else {
                return Err(McpBackendError::Internal {
                    reason: format!("no monitor runtime data available for session '{session_id}'"),
                });
            };
            let needle = query
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let mut truncated = runtime.truncated;

            if query.include_containers {
                if let Some(ref q) = needle {
                    runtime.containers.retain(|c| {
                        c.name.to_lowercase().contains(q)
                            || c.image.to_lowercase().contains(q)
                            || c.state.to_lowercase().contains(q)
                            || c.ports.to_lowercase().contains(q)
                    });
                }
                if runtime.containers.len() > query.limit {
                    truncated = true;
                    runtime.containers.truncate(query.limit);
                }
            } else {
                runtime.containers_status = "skipped".to_owned();
                runtime.containers_reason = None;
                runtime.containers.clear();
            }

            if query.include_ports {
                if let Some(ref q) = needle {
                    runtime.ports.retain(|p| {
                        p.local_port.to_string().contains(q)
                            || p.local_address.to_lowercase().contains(q)
                            || p.protocol.to_lowercase().contains(q)
                            || p.process_name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(q))
                    });
                }
                if runtime.ports.len() > query.limit {
                    truncated = true;
                    runtime.ports.truncate(query.limit);
                }
            } else {
                runtime.ports_status = "skipped".to_owned();
                runtime.ports_reason = None;
                runtime.ports.clear();
            }

            if query.include_services {
                if let Some(ref q) = needle {
                    runtime.services.retain(|s| {
                        s.name.to_lowercase().contains(q)
                            || s.state.to_lowercase().contains(q)
                            || s.description.to_lowercase().contains(q)
                    });
                }
                if runtime.services.len() > query.limit {
                    truncated = true;
                    runtime.services.truncate(query.limit);
                }
            } else {
                runtime.services_status = "skipped".to_owned();
                runtime.services_reason = None;
                runtime.services.clear();
            }

            runtime.truncated = truncated;
            Ok(runtime)
        })
    }
}
