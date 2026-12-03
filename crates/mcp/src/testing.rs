//! In-memory [`McpBackend`] double for headless protocol and integration tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use shellune_core::{ConnectionRecord, NoteBook, NoteId};
use shellune_terminal::BoundedTerminalText;
use uuid::Uuid;

use crate::approval::BoxFuture;
use crate::backend::{
    AppendNoteResult, CreateNoteInput, ExecuteCommandResult, InsertTerminalResult, McpBackend,
    McpCommandBlock, McpCommandBlocksResponse, McpHostSummary, McpNoteDetail,
    McpNoteSearchResponse, McpNoteSummary, McpSessionSummary, SearchNotesQuery,
    enforce_bounded_terminal_text, truncate_tail_utf8,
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
    /// Whether the Runbook Notes module is currently enabled (R1, R8).
    pub notes_enabled: bool,
}

impl Default for MockBackendState {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            sessions: HashMap::new(),
            notes: NoteBook::new(),
            notes_enabled: true,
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
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl McpBackend for MockMcpBackend {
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
            Ok(enforce_bounded_terminal_text(raw, max_lines, max_bytes))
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
            if !session.summary.is_live {
                return Err(McpBackendError::SessionClosed { session_id });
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
            let matched = guard.notes.search(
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
            Ok(McpNoteDetail::from_note(note))
        })
    }

    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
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
            Ok(session.summary.title.clone())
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
            Ok(ExecuteCommandResult {
                session_id,
                submitted: true,
                command,
                hint: "Use read_terminal_output or read_command_blocks to inspect output."
                    .to_owned(),
            })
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
}
