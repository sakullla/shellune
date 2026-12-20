//! Interactive human-approval gate for all MCP write, SFTP mutation,
//! host-connection, and command-execution tools (R3, R7, R8, R10).
//!
//! Every mutating tool call constructs an [`ApprovalRequest`] carrying the
//! caller identity, operation kind, target, and full payload, then awaits a
//! human decision through [`ApprovalGate`]. The only way around the prompt is
//! the user's own [`ToolPolicy`], shared through [`McpToolPolicy`]: it may refuse
//! a call outright or run a non-high-risk call without asking (R4). A high-risk
//! call always reaches the prompt.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use futures_channel::oneshot;
use serde::{Deserialize, Serialize};
use shellune_core::diff::{TextDiff, compute_line_diff, looks_binary};
use shellune_core::tool_policy::ToolPolicy;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::backend::McpSftpReadFileResult;
use crate::error::{ApprovalError, McpBackendError};

/// Boxed `Send` future alias used across object-safe async traits in this crate.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Additional target-pane context evaluated alongside an [`ApprovalOperation`] (R8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalContext {
    /// Whether the target terminal pane is currently in alternate-screen TUI mode
    /// (for example `vim`, `less`, `htop`, `top`, `tmux`).
    #[serde(default)]
    pub is_alternate_screen: bool,
}

/// Identifying metadata for the external MCP client making a request (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallerInfo {
    /// Client name reported during MCP `initialize` (e.g. `"claude-code"`, `"cursor"`).
    pub client_name: String,
    /// Optional client version reported during MCP `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// MCP session identifier issued by this server.
    pub session_id: String,
}

impl McpCallerInfo {
    /// Concise human-readable label for the approval banner (e.g. `"claude-code 1.2.0"`).
    #[must_use]
    pub fn display_label(&self) -> String {
        match self
            .client_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(version) => format!("{} {version}", self.client_name),
            None => self.client_name.clone(),
        }
    }
}

/// Exact operation and full payload shown to the user before approval (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalOperation {
    /// Insert draft text into an open terminal without pressing Enter.
    InsertTerminalText {
        /// Target session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Exact text that will be inserted into the terminal input line.
        text: String,
    },
    /// Submit and execute a command in an open terminal session.
    ExecuteTerminalCommand {
        /// Target session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Exact command text that will be submitted.
        command: String,
    },
    /// Create a new Runbook note.
    CreateNote {
        /// Title of the new note.
        title: String,
        /// Tags attached to the new note.
        tags: Vec<String>,
        /// Target scope (`global`, `host:<id>`, or `group:<path>`).
        scope: String,
        /// Full Markdown body to be written.
        body: String,
    },
    /// Update an existing Runbook note's title, tags, and Markdown body.
    UpdateNote {
        /// Target note identifier.
        note_id: String,
        /// Current title of the target note before updating.
        note_title: String,
        /// New title to write.
        title: String,
        /// New tags to write.
        tags: Vec<String>,
        /// Full Markdown body to write.
        body: String,
    },
    /// Append Markdown text to an existing Runbook note.
    AppendNote {
        /// Target note identifier.
        note_id: String,
        /// Current title of the target note.
        note_title: String,
        /// Full Markdown text that will be appended.
        addition: String,
    },
    /// Open a connection to a saved host using Shellune's local Vault/auth UI (R7, R11).
    ConnectHost {
        /// Target saved host identifier.
        host_id: String,
        /// Desensitized display name of the saved host.
        host_name: String,
        /// Wire protocol (`ssh`, `telnet`, `serial`, `rdp`, `vnc`).
        protocol: String,
        /// Optional desensitized hostname, IP, or device path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        address: Option<String>,
        /// Optional numeric TCP port.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        /// Optional group path label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        /// Local-only guard against saved account or route changes.
        #[serde(skip)]
        review_fingerprint: Option<[u8; 32]>,
    },
    /// Write UTF-8 text to a remote file over an existing multiplexed SSH SFTP session.
    SftpWriteFile {
        /// Target SSH session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Remote file path to write.
        remote_path: String,
        /// Full UTF-8 text content to write.
        content: String,
    },
    /// Upload a local file to a remote path over an existing multiplexed SSH SFTP session.
    SftpUploadFile {
        /// Target SSH session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Source path on the local machine.
        local_path: String,
        /// Destination path on the remote host.
        remote_path: String,
    },
    /// Download a remote file to a local path over an existing multiplexed SSH SFTP session.
    SftpDownloadFile {
        /// Target SSH session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Source path on the remote host.
        remote_path: String,
        /// Destination path on the local machine.
        local_path: String,
    },
    /// Delete a remote file or directory over an existing multiplexed SSH SFTP session (high-risk).
    SftpDeletePath {
        /// Target SSH session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Remote path to delete.
        remote_path: String,
        /// Whether recursive deletion of non-empty directories was requested.
        recursive: bool,
    },
    /// Rename or move a remote file/directory over an existing multiplexed SSH SFTP session.
    SftpRenamePath {
        /// Target SSH session identifier.
        session_id: String,
        /// Human-readable session title or host label.
        session_label: String,
        /// Existing remote path.
        from_path: String,
        /// New remote path.
        to_path: String,
    },
}

/// Edited payload supplied by the human reviewer before approving an operation (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditedApprovalPayload {
    /// Replaced single-line draft text for `insert_terminal_text`.
    TerminalText {
        /// Edited draft text.
        text: String,
    },
    /// Replaced command text for `execute_terminal_command`.
    TerminalCommand {
        /// Edited command string.
        command: String,
    },
    /// Replaced note fields for `create_note`.
    CreateNote {
        /// Edited note title.
        title: String,
        /// Edited note tags.
        tags: Vec<String>,
        /// Edited Markdown body.
        body: String,
    },
    /// Replaced note fields for `update_note`.
    UpdateNote {
        /// Edited note title.
        title: String,
        /// Edited note tags.
        tags: Vec<String>,
        /// Edited Markdown body.
        body: String,
    },
    /// Replaced appended Markdown text for `append_note`.
    AppendNote {
        /// Edited addition text.
        addition: String,
    },
    /// Replaced remote file text for `sftp_write_file`.
    SftpWriteFile {
        /// Edited UTF-8 file content.
        content: String,
    },
}

impl ApprovalOperation {
    /// Use the same host snapshot for the AI panel and external client approvals.
    #[must_use]
    pub fn connect_host(host: crate::backend::McpHostSummary) -> Self {
        Self::ConnectHost {
            host_id: host.id,
            host_name: host.name,
            protocol: host.protocol,
            address: host.address,
            port: host.port,
            group: host.group,
            review_fingerprint: host.review_fingerprint,
        }
    }

    /// MCP tool name associated with this operation.
    #[must_use]
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::InsertTerminalText { .. } => "insert_terminal_text",
            Self::ExecuteTerminalCommand { .. } => "execute_terminal_command",
            Self::CreateNote { .. } => "create_note",
            Self::UpdateNote { .. } => "update_note",
            Self::AppendNote { .. } => "append_note",
            Self::ConnectHost { .. } => "connect_host",
            Self::SftpWriteFile { .. } => "sftp_write_file",
            Self::SftpUploadFile { .. } => "sftp_upload_file",
            Self::SftpDownloadFile { .. } => "sftp_download_file",
            Self::SftpDeletePath { .. } => "sftp_delete_path",
            Self::SftpRenamePath { .. } => "sftp_rename_path",
        }
    }

    /// The terminal associated with a request, if any. Never infer this from focus.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::ExecuteTerminalCommand { session_id, .. }
            | Self::InsertTerminalText { session_id, .. }
            | Self::SftpWriteFile { session_id, .. }
            | Self::SftpUploadFile { session_id, .. }
            | Self::SftpDownloadFile { session_id, .. }
            | Self::SftpDeletePath { session_id, .. }
            | Self::SftpRenamePath { session_id, .. } => Some(session_id),
            _ => None,
        }
    }

    /// Text that the policy evaluates, including any edits from the reviewer.
    #[must_use]
    pub fn terminal_input(&self) -> Option<&str> {
        match self {
            Self::ExecuteTerminalCommand { command, .. } => Some(command),
            Self::InsertTerminalText { text, .. } => Some(text),
            _ => None,
        }
    }

    /// Check terminal input again after edits, before saving any grant.
    ///
    /// # Errors
    ///
    /// Returns the same validation error used at tool dispatch.
    pub fn validate_terminal_input(&self) -> Result<(), String> {
        match self {
            Self::ExecuteTerminalCommand { command, .. } => {
                crate::tools::validate_terminal_command(command)
            }
            Self::InsertTerminalText { text, .. } => {
                crate::tools::validate_terminal_draft_text(text)
            }
            _ => Ok(()),
        }
    }

    /// Short human-readable target summary (session label, host, path, or note title).
    #[must_use]
    pub fn target_label(&self) -> String {
        match self {
            Self::InsertTerminalText {
                session_id,
                session_label,
                ..
            }
            | Self::ExecuteTerminalCommand {
                session_id,
                session_label,
                ..
            } => {
                if session_label.trim().is_empty() {
                    session_id.clone()
                } else {
                    format!("{session_label} ({session_id})")
                }
            }
            Self::CreateNote { title, scope, .. } => format!("{title} [{scope}]"),
            Self::UpdateNote {
                note_id,
                note_title,
                ..
            }
            | Self::AppendNote {
                note_id,
                note_title,
                ..
            } => {
                if note_title.trim().is_empty() {
                    note_id.clone()
                } else {
                    format!("{note_title} ({note_id})")
                }
            }
            Self::ConnectHost {
                host_name,
                protocol,
                address,
                port,
                ..
            } => match (address.as_deref(), port) {
                (Some(addr), Some(p)) => format!("{host_name} ({protocol} {addr}:{p})"),
                (Some(addr), None) => format!("{host_name} ({protocol} {addr})"),
                (None, _) => format!("{host_name} ({protocol})"),
            },
            Self::SftpWriteFile {
                session_id,
                session_label,
                remote_path,
                ..
            }
            | Self::SftpUploadFile {
                session_id,
                session_label,
                remote_path,
                ..
            }
            | Self::SftpDownloadFile {
                session_id,
                session_label,
                remote_path,
                ..
            }
            | Self::SftpDeletePath {
                session_id,
                session_label,
                remote_path,
                ..
            } => {
                let host = if session_label.trim().is_empty() {
                    session_id.clone()
                } else {
                    format!("{session_label} ({session_id})")
                };
                format!("{host}:{remote_path}")
            }
            Self::SftpRenamePath {
                session_id,
                session_label,
                from_path,
                to_path,
            } => {
                let host = if session_label.trim().is_empty() {
                    session_id.clone()
                } else {
                    format!("{session_label} ({session_id})")
                };
                format!("{host}:{from_path} -> {to_path}")
            }
        }
    }

    /// Full content body shown for review in the approval dialog/banner.
    #[must_use]
    pub fn full_content(&self) -> &str {
        match self {
            Self::InsertTerminalText { text, .. } => text,
            Self::ExecuteTerminalCommand { command, .. } => command,
            Self::CreateNote { body, .. } | Self::UpdateNote { body, .. } => body,
            Self::AppendNote { addition, .. } => addition,
            Self::ConnectHost {
                address, host_name, ..
            } => address.as_deref().unwrap_or(host_name.as_str()),
            Self::SftpWriteFile { content, .. } => content,
            Self::SftpUploadFile { local_path, .. } | Self::SftpDownloadFile { local_path, .. } => {
                local_path
            }
            Self::SftpDeletePath { remote_path, .. } => remote_path,
            Self::SftpRenamePath { to_path, .. } => to_path,
        }
    }

    /// Applies an [`EditedApprovalPayload`] to produce an updated [`ApprovalOperation`]
    /// for live risk re-evaluation or post-approval execution (R8).
    ///
    /// # Errors
    ///
    /// Returns an explanation if `edit` does not match this operation's variant.
    pub fn apply_edit(&self, edit: &EditedApprovalPayload) -> Result<Self, String> {
        match (self, edit) {
            (
                Self::InsertTerminalText {
                    session_id,
                    session_label,
                    ..
                },
                EditedApprovalPayload::TerminalText { text },
            ) => Ok(Self::InsertTerminalText {
                session_id: session_id.clone(),
                session_label: session_label.clone(),
                text: text.clone(),
            }),
            (
                Self::ExecuteTerminalCommand {
                    session_id,
                    session_label,
                    ..
                },
                EditedApprovalPayload::TerminalCommand { command },
            ) => Ok(Self::ExecuteTerminalCommand {
                session_id: session_id.clone(),
                session_label: session_label.clone(),
                command: command.clone(),
            }),
            (
                Self::CreateNote { scope, .. },
                EditedApprovalPayload::CreateNote { title, tags, body },
            ) => Ok(Self::CreateNote {
                title: title.clone(),
                tags: tags.clone(),
                scope: scope.clone(),
                body: body.clone(),
            }),
            (
                Self::UpdateNote {
                    note_id,
                    note_title,
                    ..
                },
                EditedApprovalPayload::UpdateNote { title, tags, body },
            ) => Ok(Self::UpdateNote {
                note_id: note_id.clone(),
                note_title: note_title.clone(),
                title: title.clone(),
                tags: tags.clone(),
                body: body.clone(),
            }),
            (
                Self::AppendNote {
                    note_id,
                    note_title,
                    ..
                },
                EditedApprovalPayload::AppendNote { addition },
            ) => Ok(Self::AppendNote {
                note_id: note_id.clone(),
                note_title: note_title.clone(),
                addition: addition.clone(),
            }),
            (
                Self::SftpWriteFile {
                    session_id,
                    session_label,
                    remote_path,
                    ..
                },
                EditedApprovalPayload::SftpWriteFile { content },
            ) => Ok(Self::SftpWriteFile {
                session_id: session_id.clone(),
                session_label: session_label.clone(),
                remote_path: remote_path.clone(),
                content: content.clone(),
            }),
            _ => Err(format!(
                "edited approval payload does not match operation '{}'",
                self.tool_name()
            )),
        }
    }
}

/// Complete interactive approval request handed to the Shellune window (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Unique identifier for this single approval prompt.
    pub request_id: Uuid,
    /// Calling MCP client identity.
    pub caller: McpCallerInfo,
    /// Exact operation, target, and full content awaiting review.
    pub operation: ApprovalOperation,
    /// Timeout in seconds before the server automatically cancels the request.
    pub timeout_secs: u64,
}

/// Decision made by the human user in the Shellune window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// The user explicitly approved this single call unchanged.
    Approved,
    /// The user edited the payload and explicitly approved this single call (R8).
    ApprovedWithEdit(EditedApprovalPayload),
    /// The user explicitly rejected this call.
    Denied {
        /// Optional explanation supplied by the UI.
        reason: Option<String>,
    },
}

/// Structured change preview for an `sftp_write_file` approval request (R7).
///
/// Explicitly distinguishes line-level modifications, newly created files,
/// binary or oversized files, and preflight read failures so the approval UI
/// never fabricates an empty diff when the current remote file cannot be
/// compared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum SftpWriteDiff {
    /// Target remote file exists as UTF-8 text within the comparison byte cap;
    /// carries the structured line-level [`TextDiff`] against the proposed content.
    Modified(TextDiff),
    /// Target remote path does not exist yet; summarizes the new file to be created.
    NewFile {
        /// Number of logical lines in the proposed content.
        lines: usize,
        /// UTF-8 byte length of the proposed content.
        bytes: usize,
    },
    /// Target remote file is binary (NUL byte or invalid UTF-8) or exceeds the
    /// comparison byte limit (256 KiB); line-level diff cannot be computed.
    BinaryOrTooLarge {
        /// Total remote file size in bytes, when reported by the backend.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_bytes: Option<u64>,
    },
    /// Preflight read of the current remote file failed (for example permission
    /// denied, target is a directory, or transient SFTP error).
    ReadFailed(String),
}

impl SftpWriteDiff {
    /// Computes a structured [`Self::Modified`] diff between existing remote
    /// UTF-8 text and the proposed replacement content.
    #[must_use]
    pub fn from_existing(old_content: &str, new_content: &str) -> Self {
        Self::Modified(compute_line_diff(old_content, new_content))
    }

    /// Builds a [`Self::NewFile`] summary for a remote path that does not yet exist.
    #[must_use]
    pub fn new_file(content: &str) -> Self {
        let lines = if content.is_empty() {
            0
        } else {
            content.lines().count()
        };
        Self::NewFile {
            lines,
            bytes: content.len(),
        }
    }

    /// Builds a [`Self::BinaryOrTooLarge`] marker when the existing remote file
    /// is binary or exceeds the preflight diff size limit.
    #[must_use]
    pub const fn binary_or_too_large(remote_bytes: Option<u64>) -> Self {
        Self::BinaryOrTooLarge { remote_bytes }
    }

    /// Builds a [`Self::ReadFailed`] marker when reading the current remote file
    /// failed prior to approval.
    #[must_use]
    pub fn read_failed(reason: impl Into<String>) -> Self {
        Self::ReadFailed(reason.into())
    }

    /// Returns `true` when line-level diff could not be computed for a
    /// potentially existing remote file (`BinaryOrTooLarge` or `ReadFailed`),
    /// signaling that overwriting carries unverified overwrite risk.
    #[must_use]
    pub const fn is_overwrite_warning(&self) -> bool {
        matches!(self, Self::BinaryOrTooLarge { .. } | Self::ReadFailed(_))
    }
}

/// Preflight change preview and optional original-text baseline attached to an
/// `sftp_write_file` approval prompt (R7).
///
/// Keeping the readable remote baseline alongside [`SftpWriteDiff`] allows
/// interactive approval cards and banners to recompute line-level diffs live
/// when the reviewer edits the proposed content in place without extra SFTP
/// round-trips.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpWritePreview {
    /// Structured diff summary for the initially proposed content.
    pub diff: SftpWriteDiff,
    /// Original remote UTF-8 content when the existing remote file was read
    /// completely within the comparison byte cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline_text: Option<String>,
}

impl SftpWritePreview {
    /// Creates a preview for modifying an existing readable UTF-8 remote file.
    #[must_use]
    pub fn modified(baseline_text: String, proposed_content: &str) -> Self {
        let diff = SftpWriteDiff::from_existing(&baseline_text, proposed_content);
        Self {
            diff,
            baseline_text: Some(baseline_text),
        }
    }

    /// Creates a preview for writing a new remote file.
    #[must_use]
    pub fn new_file(proposed_content: &str) -> Self {
        Self {
            diff: SftpWriteDiff::new_file(proposed_content),
            baseline_text: None,
        }
    }

    /// Creates a preview for a binary or oversized existing remote file.
    #[must_use]
    pub const fn binary_or_too_large(remote_bytes: Option<u64>) -> Self {
        Self {
            diff: SftpWriteDiff::binary_or_too_large(remote_bytes),
            baseline_text: None,
        }
    }

    /// Creates a preview for a failed remote preflight read.
    #[must_use]
    pub fn read_failed(reason: impl Into<String>) -> Self {
        Self {
            diff: SftpWriteDiff::read_failed(reason),
            baseline_text: None,
        }
    }

    /// Classifies a bounded `sftp_read_file` preflight result into a structured
    /// [`SftpWritePreview`] without ever fabricating an empty diff on failure,
    /// binary content, or truncation (R7).
    #[must_use]
    pub fn from_read_result(
        result: Result<McpSftpReadFileResult, McpBackendError>,
        proposed_content: &str,
        max_bytes: usize,
    ) -> Self {
        match result {
            Ok(read) => {
                let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
                if read.truncated
                    || read.total_bytes > max_bytes_u64
                    || read.content.len() > max_bytes
                    || looks_binary(read.content.as_bytes())
                {
                    let remote_bytes = if read.total_bytes > 0 {
                        Some(read.total_bytes)
                    } else if !read.content.is_empty() {
                        Some(u64::try_from(read.content.len()).unwrap_or(u64::MAX))
                    } else {
                        None
                    };
                    Self::binary_or_too_large(remote_bytes)
                } else {
                    Self::modified(read.content, proposed_content)
                }
            }
            Err(McpBackendError::BinaryFileRejected { .. }) => Self::binary_or_too_large(None),
            Err(error) if is_remote_path_not_found(&error) => Self::new_file(proposed_content),
            Err(error) => Self::read_failed(error.to_string()),
        }
    }

    /// Initial structured diff summary computed before approval.
    #[must_use]
    pub const fn diff(&self) -> &SftpWriteDiff {
        &self.diff
    }

    /// Original remote UTF-8 content when available (`Modified` previews only).
    #[must_use]
    pub fn baseline_text(&self) -> Option<&str> {
        self.baseline_text.as_deref()
    }

    /// Recomputes [`SftpWriteDiff`] against `edited_content` for live in-place
    /// editing inside the approval UI.
    #[must_use]
    pub fn recompute(&self, edited_content: &str) -> SftpWriteDiff {
        if let Some(baseline) = self.baseline_text.as_deref() {
            SftpWriteDiff::from_existing(baseline, edited_content)
        } else if matches!(self.diff, SftpWriteDiff::NewFile { .. }) {
            SftpWriteDiff::new_file(edited_content)
        } else {
            self.diff.clone()
        }
    }
}

fn is_remote_path_not_found(error: &McpBackendError) -> bool {
    match error {
        McpBackendError::InvalidInput { reason } | McpBackendError::Internal { reason } => {
            let lower = reason.to_ascii_lowercase();
            ((lower.starts_with("remote or local path '") || lower.starts_with("remote path '"))
                && lower.ends_with("' was not found"))
                || lower.starts_with("no such file")
        }
        _ => false,
    }
}

/// Async boundary used by [`crate::McpServer`] to request interactive user
/// approval before executing any mutating tool.
pub trait ApprovalGate: Send + Sync + 'static {
    /// Submits `request` and awaits the user's decision.
    fn request_approval(
        &self,
        request: ApprovalRequest,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>>;

    /// Submits `request` along with additional target-pane [`ApprovalContext`]
    /// (such as alternate-screen TUI mode) and awaits the user's decision.
    fn request_approval_with_context(
        &self,
        request: ApprovalRequest,
        _context: ApprovalContext,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_approval(request)
    }

    /// Bind a request to the process generation reviewed by the user.
    fn request_for_session(
        &self,
        request: ApprovalRequest,
        context: ApprovalContext,
        _session_tag: Option<shellune_core::EventTag>,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_approval_with_context(request, context)
    }

    /// Bind a request to the process generation reviewed by the user along with
    /// optional preflight `sftp_write_file` diff preview metadata (R7).
    fn request_for_session_with_preview(
        &self,
        request: ApprovalRequest,
        context: ApprovalContext,
        session_tag: Option<shellune_core::EventTag>,
        _sftp_write_preview: Option<SftpWritePreview>,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_for_session(request, context, session_tag)
    }
}

/// One live approval prompt waiting for a decision from the Shellune UI.
///
/// Dropping a [`PendingApproval`] without calling [`Self::approve`],
/// [`Self::approve_with_edit`], or [`Self::deny`] automatically rejects the
/// waiting MCP request so no caller ever hangs indefinitely.
#[derive(Debug)]
pub struct PendingApproval {
    request: ApprovalRequest,
    context: ApprovalContext,
    session_tag: Option<shellune_core::EventTag>,
    sftp_write_preview: Option<SftpWritePreview>,
    responder: Option<oneshot::Sender<ApprovalDecision>>,
}

impl PendingApproval {
    /// Backend-private process tag. Never supplied by the MCP client.
    #[must_use]
    pub const fn session_tag(&self) -> Option<shellune_core::EventTag> {
        self.session_tag
    }

    /// The approval prompt details to render in the Shellune window.
    #[must_use]
    pub fn request(&self) -> &ApprovalRequest {
        &self.request
    }

    /// Additional target-pane context for this pending approval.
    #[must_use]
    pub const fn context(&self) -> ApprovalContext {
        self.context
    }

    /// Preflight SFTP write diff preview (and baseline text) attached to an
    /// `sftp_write_file` approval request, if available (R7).
    #[must_use]
    pub const fn sftp_write_preview(&self) -> Option<&SftpWritePreview> {
        self.sftp_write_preview.as_ref()
    }

    /// Structured [`SftpWriteDiff`] computed prior to prompting for an
    /// `sftp_write_file` approval, if available (R7).
    #[must_use]
    pub fn sftp_write_diff(&self) -> Option<&SftpWriteDiff> {
        self.sftp_write_preview.as_ref().map(SftpWritePreview::diff)
    }

    /// Recomputes the [`SftpWriteDiff`] against live in-place edited content
    /// for an `sftp_write_file` approval (R7).
    #[must_use]
    pub fn sftp_write_diff_for_content(&self, content: &str) -> Option<SftpWriteDiff> {
        self.sftp_write_preview
            .as_ref()
            .map(|preview| preview.recompute(content))
    }

    /// Recomputes the [`SftpWriteDiff`] for an [`EditedApprovalPayload::SftpWriteFile`]
    /// edit, returning `None` for non-`SftpWriteFile` edits or approvals without a preview.
    #[must_use]
    pub fn sftp_write_diff_with_edit(&self, edit: &EditedApprovalPayload) -> Option<SftpWriteDiff> {
        match edit {
            EditedApprovalPayload::SftpWriteFile { content } => {
                self.sftp_write_diff_for_content(content)
            }
            _ => None,
        }
    }

    /// Whether the target terminal pane is currently in alternate-screen TUI mode.
    #[must_use]
    pub const fn is_alternate_screen(&self) -> bool {
        self.context.is_alternate_screen
    }

    /// Evaluates deterministic risk warnings for this pending approval including
    /// alternate-screen TUI context.
    #[must_use]
    pub fn assess_risk(&self) -> ApprovalRiskAssessment {
        assess_approval_risk_with_context(&self.request.operation, self.context)
    }

    /// Applies an [`EditedApprovalPayload`] and re-evaluates deterministic risk
    /// warnings with the original target-pane [`ApprovalContext`] (R7, R8).
    ///
    /// # Errors
    ///
    /// Returns an explanation if `edit` does not match this approval's operation.
    pub fn assess_risk_with_edit(
        &self,
        edit: &EditedApprovalPayload,
    ) -> Result<ApprovalRiskAssessment, String> {
        let updated = self.request.operation.apply_edit(edit)?;
        Ok(assess_approval_risk_with_context(&updated, self.context))
    }

    /// Unique identifier of this pending approval.
    #[must_use]
    pub fn request_id(&self) -> Uuid {
        self.request.request_id
    }

    /// Whether the waiting MCP call has already timed out or been cancelled
    /// (for example because the MCP Server was turned off, the token rotated,
    /// or the client sent `notifications/cancelled`).
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.responder
            .as_ref()
            .is_none_or(oneshot::Sender::is_canceled)
    }

    /// Approves this single operation unchanged. Returns `false` if the request
    /// already timed out or was cancelled before the click arrived.
    pub fn approve(mut self) -> bool {
        self.responder
            .take()
            .is_some_and(|tx| tx.send(ApprovalDecision::Approved).is_ok())
    }

    /// Approves this single operation with a human-edited payload (R8). Returns
    /// `false` if the request already timed out or was cancelled.
    pub fn approve_with_edit(mut self, payload: EditedApprovalPayload) -> bool {
        self.responder
            .take()
            .is_some_and(|tx| tx.send(ApprovalDecision::ApprovedWithEdit(payload)).is_ok())
    }

    /// Rejects this operation. Returns `false` if the request already timed out
    /// or was cancelled.
    pub fn deny(mut self, reason: Option<String>) -> bool {
        self.responder
            .take()
            .is_some_and(|tx| tx.send(ApprovalDecision::Denied { reason }).is_ok())
    }
}

/// Receiver end consumed by the Shellune GPUI window (`cx.spawn`) to display
/// non-blocking approval banners/modals without touching any Tokio reactor.
#[derive(Debug)]
pub struct ApprovalReceiver {
    rx: mpsc::UnboundedReceiver<PendingApproval>,
}

impl ApprovalReceiver {
    /// Awaits the next pending approval request, returning `None` once all
    /// senders are dropped.
    pub async fn recv(&mut self) -> Option<PendingApproval> {
        self.rx.recv().await
    }

    /// Attempts to dequeue a pending approval without awaiting.
    pub fn try_recv(&mut self) -> Option<PendingApproval> {
        self.rx.try_recv().ok()
    }

    /// Closes the receiver so future approval submissions fail immediately with
    /// [`ApprovalError::Unavailable`].
    pub fn close(&mut self) {
        self.rx.close();
    }
}

/// Channel-backed [`ApprovalGate`] connecting the Tokio MCP server to a GPUI
/// window (or test harness) without blocking either side.
#[derive(Clone, Debug)]
pub struct ChannelApprovalGate {
    tx: mpsc::UnboundedSender<PendingApproval>,
}

impl ApprovalGate for ChannelApprovalGate {
    fn request_approval(
        &self,
        request: ApprovalRequest,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_approval_with_context(request, ApprovalContext::default())
    }

    fn request_approval_with_context(
        &self,
        request: ApprovalRequest,
        context: ApprovalContext,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_for_session(request, context, None)
    }

    fn request_for_session(
        &self,
        request: ApprovalRequest,
        context: ApprovalContext,
        session_tag: Option<shellune_core::EventTag>,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        self.request_for_session_with_preview(request, context, session_tag, None)
    }

    fn request_for_session_with_preview(
        &self,
        request: ApprovalRequest,
        context: ApprovalContext,
        session_tag: Option<shellune_core::EventTag>,
        sftp_write_preview: Option<SftpWritePreview>,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (responder, rx) = oneshot::channel();
            let pending = PendingApproval {
                request,
                session_tag,
                sftp_write_preview,
                context,
                responder: Some(responder),
            };
            tx.send(pending).map_err(|_| ApprovalError::Unavailable)?;
            match rx.await {
                Ok(decision) => Ok(decision),
                Err(_) => Err(ApprovalError::Denied {
                    reason: Some("approval prompt was dismissed".to_owned()),
                }),
            }
        })
    }
}

/// Shared, live-updatable [`ToolPolicy`] consulted before every approval prompt (R4).
///
/// Clones share one policy: the window keeps a clone and calls [`Self::set`] when
/// the user changes a setting, and the next tool call sees the new policy. The
/// default handle holds [`ToolPolicy::default`], which asks for every write tool
/// exactly as before policies existed.
#[derive(Clone, Default)]
pub struct McpToolPolicy(Arc<RwLock<ToolPolicy>>);

impl McpToolPolicy {
    /// Creates a handle holding `policy`.
    #[must_use]
    pub fn new(policy: ToolPolicy) -> Self {
        Self(Arc::new(RwLock::new(policy)))
    }

    /// Replaces the policy for every clone of this handle.
    pub fn set(&self, policy: ToolPolicy) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// The policy in force right now.
    #[must_use]
    pub fn snapshot(&self) -> ToolPolicy {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl std::fmt::Debug for McpToolPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("McpToolPolicy")
            .field(&self.snapshot())
            .finish()
    }
}

/// Creates a paired [`ChannelApprovalGate`] (passed to [`crate::McpServer`])
/// and [`ApprovalReceiver`] (polled by the Shellune window).
#[must_use]
pub fn approval_channel() -> (ChannelApprovalGate, ApprovalReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    (ChannelApprovalGate { tx }, ApprovalReceiver { rx })
}

// ---------------------------------------------------------------------------
// Deterministic high-risk command & TUI classifier (R3, R8, R10).
// Drives UI warning prominence; a high-risk call always asks, even when the
// tool policy would otherwise run it without approval.
// ---------------------------------------------------------------------------

/// Advisory risk level shown alongside an interactive approval prompt (R8).
///
/// Whether a [`Self::Standard`] operation asks first follows the user's tool
/// policy; a [`Self::High`] operation always asks for explicit per-call human
/// approval in the Shellune window, whatever the policy says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalRiskLevel {
    /// Standard interactive approval prompt.
    Standard,
    /// Elevated warning highlighting privileged, destructive, remote-script,
    /// alternate-screen TUI, or multi-line command execution.
    High,
}

/// Specific deterministic risk pattern matched by [`assess_approval_risk`] and
/// [`assess_approval_risk_with_context`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalRiskReason {
    /// Privilege escalation (`sudo`, `su`, `doas`, `pkexec`).
    PrivilegeEscalation,
    /// Destructive filesystem or block-device command (`rm -rf`, `mkfs`, `dd`, `shred`, `wipefs`, `sftp_delete_path`).
    DestructiveFilesystem,
    /// Host reboot, shutdown, poweroff, or halt command.
    SystemPowerControl,
    /// Stopping/disabling system services or force-killing processes (`systemctl stop`, `kill -9`).
    ServiceOrProcessDisruption,
    /// Piping remote content directly into a shell or script interpreter (`curl|sh`, `wget|bash`).
    RemotePipeToShell,
    /// Destructive SQL statement (`DROP TABLE/DATABASE/SCHEMA`, `TRUNCATE`).
    DestructiveSql,
    /// Multi-line shell script containing embedded line breaks.
    MultilineScript,
    /// Recursive permission or ownership changes on system paths (`chmod -R`, `chown -R`).
    RecursivePermissionChange,
    /// Firewall flushing/disabling or scheduled job removal (`iptables -F`, `nft flush`, `ufw disable`, `crontab -r`).
    FirewallOrScheduleDisruption,
    /// Destructive VCS or infrastructure commands (`git push --force`, `git reset --hard`, `kubectl delete`, `helm uninstall`, `terraform destroy`, `docker rm -f`).
    DestructiveVcsOrInfra,
    /// Unconditional SQL `DELETE FROM` without a `WHERE` clause.
    UnconditionalSqlDelete,
    /// Writing directly to raw devices (`/dev/*`) or system configuration (`/etc/*`).
    RawDeviceOrEtcWrite,
    /// Embedded non-newline control or escape characters (e.g. `ESC`, `Ctrl-C`, `NUL`).
    ControlCharacters,
    /// Target terminal pane is currently running a full-screen alternate-screen TUI program (`vim`, `less`, `htop`, etc.).
    AlternateScreenTui,
}

/// Deterministic risk assessment returned by [`assess_approval_risk`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRiskAssessment {
    /// Overall advisory risk level (`High` iff [`Self::reasons`] is non-empty).
    pub level: ApprovalRiskLevel,
    /// Deduplicated, deterministically ordered matched risk reasons.
    pub reasons: Vec<ApprovalRiskReason>,
}

impl ApprovalRiskAssessment {
    /// Returns `true` when the operation was classified as high risk.
    #[must_use]
    pub const fn is_high(&self) -> bool {
        matches!(self.level, ApprovalRiskLevel::High)
    }
}

/// Deterministically classifies an [`ApprovalOperation`] for elevated UI risk
/// warnings without introducing any auto-approve bypass (R8, R10).
#[must_use]
pub fn assess_approval_risk(operation: &ApprovalOperation) -> ApprovalRiskAssessment {
    assess_approval_risk_with_context(operation, ApprovalContext::default())
}

/// Deterministically classifies an [`ApprovalOperation`] with target-pane
/// [`ApprovalContext`] (including alternate-screen TUI protection) (R3, R8, R10).
#[must_use]
pub fn assess_approval_risk_with_context(
    operation: &ApprovalOperation,
    context: ApprovalContext,
) -> ApprovalRiskAssessment {
    let mut flags = RiskFlags::default();

    match operation {
        ApprovalOperation::ExecuteTerminalCommand { command, .. } => {
            if has_non_newline_control_chars(command) {
                flags.control_characters = true;
            }
            let trimmed = command.trim_end_matches(['\r', '\n']);
            if trimmed.contains('\n') || trimmed.contains('\r') {
                flags.multiline_script = true;
            }
            if context.is_alternate_screen {
                flags.alternate_screen_tui = true;
            }
            scan_command_risk(trimmed, 0, &mut flags);
        }
        ApprovalOperation::InsertTerminalText { text, .. } => {
            if has_non_newline_control_chars(text) {
                flags.control_characters = true;
            }
            if context.is_alternate_screen {
                flags.alternate_screen_tui = true;
            }
        }
        ApprovalOperation::SftpDeletePath { .. } => {
            flags.destructive_filesystem = true;
        }
        ApprovalOperation::SftpWriteFile { remote_path, .. }
        | ApprovalOperation::SftpUploadFile { remote_path, .. } => {
            if is_sensitive_device_or_etc_target(remote_path) {
                flags.raw_device_or_etc_write = true;
            }
        }
        ApprovalOperation::SftpRenamePath {
            from_path, to_path, ..
        } => {
            if is_sensitive_device_or_etc_target(from_path)
                || is_sensitive_device_or_etc_target(to_path)
            {
                flags.raw_device_or_etc_write = true;
            }
        }
        ApprovalOperation::CreateNote { .. }
        | ApprovalOperation::UpdateNote { .. }
        | ApprovalOperation::AppendNote { .. }
        | ApprovalOperation::ConnectHost { .. }
        | ApprovalOperation::SftpDownloadFile { .. } => {}
    }

    flags.into_assessment()
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct RiskFlags {
    privilege_escalation: bool,
    destructive_filesystem: bool,
    system_power_control: bool,
    service_or_process_disruption: bool,
    remote_pipe_to_shell: bool,
    destructive_sql: bool,
    multiline_script: bool,
    recursive_permission_change: bool,
    firewall_or_schedule_disruption: bool,
    destructive_vcs_or_infra: bool,
    unconditional_sql_delete: bool,
    raw_device_or_etc_write: bool,
    control_characters: bool,
    alternate_screen_tui: bool,
}

impl RiskFlags {
    fn into_assessment(self) -> ApprovalRiskAssessment {
        let mut reasons = Vec::new();
        if self.privilege_escalation {
            reasons.push(ApprovalRiskReason::PrivilegeEscalation);
        }
        if self.destructive_filesystem {
            reasons.push(ApprovalRiskReason::DestructiveFilesystem);
        }
        if self.system_power_control {
            reasons.push(ApprovalRiskReason::SystemPowerControl);
        }
        if self.service_or_process_disruption {
            reasons.push(ApprovalRiskReason::ServiceOrProcessDisruption);
        }
        if self.remote_pipe_to_shell {
            reasons.push(ApprovalRiskReason::RemotePipeToShell);
        }
        if self.destructive_sql {
            reasons.push(ApprovalRiskReason::DestructiveSql);
        }
        if self.multiline_script {
            reasons.push(ApprovalRiskReason::MultilineScript);
        }
        if self.recursive_permission_change {
            reasons.push(ApprovalRiskReason::RecursivePermissionChange);
        }
        if self.firewall_or_schedule_disruption {
            reasons.push(ApprovalRiskReason::FirewallOrScheduleDisruption);
        }
        if self.destructive_vcs_or_infra {
            reasons.push(ApprovalRiskReason::DestructiveVcsOrInfra);
        }
        if self.unconditional_sql_delete {
            reasons.push(ApprovalRiskReason::UnconditionalSqlDelete);
        }
        if self.raw_device_or_etc_write {
            reasons.push(ApprovalRiskReason::RawDeviceOrEtcWrite);
        }
        if self.control_characters {
            reasons.push(ApprovalRiskReason::ControlCharacters);
        }
        if self.alternate_screen_tui {
            reasons.push(ApprovalRiskReason::AlternateScreenTui);
        }
        let level = if reasons.is_empty() {
            ApprovalRiskLevel::Standard
        } else {
            ApprovalRiskLevel::High
        };
        ApprovalRiskAssessment { level, reasons }
    }
}

fn has_non_newline_control_chars(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

const MAX_RISK_SCAN_DEPTH: u8 = 4;

fn scan_command_risk(command: &str, depth: u8, flags: &mut RiskFlags) {
    if depth > MAX_RISK_SCAN_DEPTH || command.trim().is_empty() {
        return;
    }

    let pipelines = split_into_pipelines(command);
    let mut has_sql_client = false;

    for pipeline in &pipelines {
        let mut saw_remote_fetcher = false;
        for stage in pipeline {
            let effective_stage = unwrap_outer_parens(stage).unwrap_or(stage);
            if stage_writes_to_raw_device_or_etc(effective_stage) {
                flags.raw_device_or_etc_write = true;
            }
            if contains_unconditional_sql_delete(effective_stage) {
                flags.unconditional_sql_delete = true;
            }
            let tokens = tokenize_shell_words(effective_stage);
            if tokens.is_empty() {
                continue;
            }
            let (head_opt, is_sql_client) = inspect_stage_tokens(&tokens, depth, flags);
            if is_sql_client {
                has_sql_client = true;
            }
            if let Some(head) = head_opt {
                if saw_remote_fetcher && is_script_interpreter(&head) {
                    flags.remote_pipe_to_shell = true;
                }
                if is_remote_fetcher(&head) {
                    saw_remote_fetcher = true;
                }
                if is_script_interpreter(&head) && stage_has_remote_process_substitution(stage) {
                    flags.remote_pipe_to_shell = true;
                }
            }
            if unwrap_outer_parens(stage).is_some_and(subshell_ends_with_remote_fetcher) {
                saw_remote_fetcher = true;
            }
        }
    }

    if contains_destructive_sql(command, has_sql_client) {
        flags.destructive_sql = true;
    }

    // Recursively inspect `$(...)`, backtick command substitutions, and bare
    // `(...)` subshells (bounded by MAX_RISK_SCAN_DEPTH).
    if depth < MAX_RISK_SCAN_DEPTH {
        for sub in extract_nested_commands(command) {
            scan_command_risk(&sub, depth + 1, flags);
        }
    }
}

/// Splits a shell command into top-level list items (`;`, `&&`, `||`, `\n`, `&`),
/// where each item is a sequence of pipeline stages separated by unquoted `|`.
fn split_into_pipelines(input: &str) -> Vec<Vec<String>> {
    let mut pipelines: Vec<Vec<String>> = Vec::new();
    let mut current_pipeline: Vec<String> = Vec::new();
    let mut current_stage = String::new();

    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut paren_depth: usize = 0;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            current_stage.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            current_stage.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            current_stage.push(ch);
            i += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            current_stage.push(ch);
            i += 1;
            continue;
        }

        if !in_single && !in_double {
            if ch == '(' {
                paren_depth += 1;
                current_stage.push(ch);
                i += 1;
                continue;
            }
            if ch == ')' && paren_depth > 0 {
                paren_depth -= 1;
                current_stage.push(ch);
                i += 1;
                continue;
            }
            if paren_depth == 0 {
                let next = chars.get(i + 1).copied();
                if ch == '|' && next == Some('|') {
                    push_stage_and_pipeline(
                        &mut current_stage,
                        &mut current_pipeline,
                        &mut pipelines,
                    );
                    i += 2;
                    continue;
                }
                if ch == '&' && next == Some('&') {
                    push_stage_and_pipeline(
                        &mut current_stage,
                        &mut current_pipeline,
                        &mut pipelines,
                    );
                    i += 2;
                    continue;
                }
                if ch == '|' && next == Some('&') {
                    // `|&` is bash pipe of stdout+stderr.
                    let trimmed = current_stage.trim();
                    if !trimmed.is_empty() {
                        current_pipeline.push(trimmed.to_owned());
                    }
                    current_stage.clear();
                    i += 2;
                    continue;
                }
                if ch == '|' {
                    let trimmed = current_stage.trim();
                    if !trimmed.is_empty() {
                        current_pipeline.push(trimmed.to_owned());
                    }
                    current_stage.clear();
                    i += 1;
                    continue;
                }
                if matches!(ch, ';' | '\n' | '\r') {
                    push_stage_and_pipeline(
                        &mut current_stage,
                        &mut current_pipeline,
                        &mut pipelines,
                    );
                    i += 1;
                    continue;
                }
                if ch == '&' {
                    // Preserve fd/stream redirections such as `2>&1`, `<&0`, `&>/dev/null`.
                    let prev = i.checked_sub(1).and_then(|p| chars.get(p).copied());
                    let is_redirection = matches!(prev, Some('>' | '<')) || next == Some('>');
                    if !is_redirection {
                        push_stage_and_pipeline(
                            &mut current_stage,
                            &mut current_pipeline,
                            &mut pipelines,
                        );
                        i += 1;
                        continue;
                    }
                }
                if ch == '#' && current_stage.trim().is_empty() {
                    // Skip shell comment until newline.
                    while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                        i += 1;
                    }
                    continue;
                }
            }
        }

        current_stage.push(ch);
        i += 1;
    }

    push_stage_and_pipeline(&mut current_stage, &mut current_pipeline, &mut pipelines);
    pipelines
}

fn push_stage_and_pipeline(
    current_stage: &mut String,
    current_pipeline: &mut Vec<String>,
    pipelines: &mut Vec<Vec<String>>,
) {
    let trimmed = current_stage.trim();
    if !trimmed.is_empty() {
        current_pipeline.push(trimmed.to_owned());
    }
    current_stage.clear();
    if !current_pipeline.is_empty() {
        pipelines.push(std::mem::take(current_pipeline));
    }
}

/// Tokenizes one shell pipeline stage into unquoted words.
fn tokenize_shell_words(stage: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut had_token = false;

    for ch in stage.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            had_token = true;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            had_token = true;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            had_token = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            had_token = true;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if had_token {
                words.push(std::mem::take(&mut current));
                had_token = false;
            }
            continue;
        }
        current.push(ch);
        had_token = true;
    }
    if had_token {
        words.push(current);
    }
    words
}

/// Inspects a single stage's tokens, peeling compound shell keywords/punctuators
/// (`!`, `{`, `if`, `then`, `elif`, `else`, `do`, etc.), env assignments, and
/// transparent wrappers (`sudo`, `doas`, `env`, `nohup`, `time`, etc.).
///
/// Returns `(effective_command_basename, is_sql_client)`.
fn inspect_stage_tokens(
    tokens: &[String],
    depth: u8,
    flags: &mut RiskFlags,
) -> (Option<String>, bool) {
    let mut end = tokens.len();
    while end > 0 && tokens[end - 1] == "}" {
        end -= 1;
    }
    let tokens = &tokens[..end];
    let mut idx = 0;
    let mut is_sql_client = false;

    while idx < tokens.len() {
        let token = tokens[idx].as_str();
        // Skip leading compound control-flow keywords, brace-group delimiters,
        // negation `!`, and shell environment assignments (`FOO=bar`).
        if matches!(
            token,
            "!" | "{"
                | "}"
                | "if"
                | "then"
                | "elif"
                | "else"
                | "fi"
                | "do"
                | "done"
                | "while"
                | "until"
                | "esac"
        ) || is_env_assignment(token)
        {
            idx += 1;
            continue;
        }
        let cmd = command_basename(token);
        match cmd.as_str() {
            "sudo" | "doas" | "pkexec" => {
                flags.privilege_escalation = true;
                idx = skip_privilege_wrapper_flags(&cmd, tokens, idx + 1);
            }
            "su" => {
                flags.privilege_escalation = true;
                if let Some(inline_cmd) = extract_shell_c_argument(&tokens[idx + 1..]) {
                    scan_command_risk(inline_cmd, depth + 1, flags);
                }
                return (Some(cmd), is_sql_client);
            }
            "env" | "nohup" | "time" | "command" | "exec" | "builtin" => {
                idx = skip_generic_wrapper_flags(tokens, idx + 1);
            }
            "nice" => {
                idx = skip_nice_flags(tokens, idx + 1);
            }
            "timeout" => {
                idx = skip_timeout_args(tokens, idx + 1);
            }
            "xargs" | "watch" => {
                idx = skip_generic_wrapper_flags(tokens, idx + 1);
            }
            _ => {
                let args = &tokens[idx + 1..];
                if is_sql_client_command(&cmd) {
                    is_sql_client = true;
                }
                classify_effective_command(&cmd, args, depth, flags);
                return (Some(cmd), is_sql_client);
            }
        }
    }

    (None, is_sql_client)
}

fn classify_effective_command(cmd: &str, args: &[String], depth: u8, flags: &mut RiskFlags) {
    match cmd {
        "rm" => {
            if is_destructive_rm(args) {
                flags.destructive_filesystem = true;
            }
        }
        "dd" | "shred" | "wipefs" | "fdisk" | "parted" | "sgdisk" | "blkdiscard" => {
            flags.destructive_filesystem = true;
        }
        other if other == "mkfs" || other.starts_with("mkfs.") => {
            flags.destructive_filesystem = true;
        }
        "reboot" | "shutdown" | "poweroff" | "halt" => {
            flags.system_power_control = true;
        }
        "init" | "telinit" => {
            if args.iter().any(|arg| matches!(arg.as_str(), "0" | "6")) {
                flags.system_power_control = true;
            }
        }
        "systemctl" => {
            if let Some(subcmd) = first_systemctl_subcommand(args) {
                match subcmd {
                    "reboot" | "poweroff" | "halt" | "kexec" => {
                        flags.system_power_control = true;
                    }
                    "stop" | "disable" | "mask" | "kill" => {
                        flags.service_or_process_disruption = true;
                    }
                    _ => {}
                }
            }
        }
        "service" => {
            if args.get(1).is_some_and(|action| action == "stop") {
                flags.service_or_process_disruption = true;
            }
        }
        "kill" | "killall" | "pkill" => {
            if has_sigkill_flag(args) {
                flags.service_or_process_disruption = true;
            }
        }
        "chmod" | "chown" => {
            if is_recursive_system_permission_change(cmd, args) {
                flags.recursive_permission_change = true;
            }
        }
        "iptables" | "ip6tables" | "ebtables" | "arptables" => {
            if is_destructive_iptables(args) {
                flags.firewall_or_schedule_disruption = true;
            }
        }
        "nft" => {
            if is_destructive_nft(args) {
                flags.firewall_or_schedule_disruption = true;
            }
        }
        "ufw" => {
            if first_positional(args)
                .is_some_and(|sub| matches!(sub.to_ascii_lowercase().as_str(), "disable" | "reset"))
            {
                flags.firewall_or_schedule_disruption = true;
            }
        }
        "firewall-cmd" => {
            if args.iter().any(|arg| arg == "--panic-on") {
                flags.firewall_or_schedule_disruption = true;
            }
        }
        "crontab" => {
            if is_destructive_crontab(args) {
                flags.firewall_or_schedule_disruption = true;
            }
        }
        "git" => {
            if is_destructive_git(args) {
                flags.destructive_vcs_or_infra = true;
            }
        }
        "kubectl" => {
            if first_kubectl_subcommand(args) == Some("delete") {
                flags.destructive_vcs_or_infra = true;
            }
        }
        "helm" => {
            if first_helm_subcommand(args).is_some_and(|sub| matches!(sub, "uninstall" | "delete"))
            {
                flags.destructive_vcs_or_infra = true;
            }
        }
        "terraform" | "tofu" => {
            if is_destructive_terraform(args) {
                flags.destructive_vcs_or_infra = true;
            }
        }
        "docker" | "podman" => {
            if is_destructive_container_cmd(args) {
                flags.destructive_vcs_or_infra = true;
            }
        }
        "tee" => {
            if tee_targets_raw_device_or_etc(args) {
                flags.raw_device_or_etc_write = true;
            }
        }
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" => {
            if let Some(inline_cmd) = extract_shell_c_argument(args) {
                scan_command_risk(inline_cmd, depth + 1, flags);
            }
        }
        _ => {}
    }
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().enumerate().all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic() || b == b'_'
            } else {
                b.is_ascii_alphanumeric() || b == b'_'
            }
        })
}

fn command_basename(token: &str) -> String {
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    base.to_ascii_lowercase()
}

fn skip_privilege_wrapper_flags(wrapper: &str, tokens: &[String], mut idx: usize) -> usize {
    while idx < tokens.len() {
        let arg = tokens[idx].as_str();
        if arg == "--" {
            return idx + 1;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        // Options that consume the next argument as a value.
        let takes_value = match wrapper {
            "sudo" => matches!(
                arg,
                "-u" | "-g"
                    | "-C"
                    | "-D"
                    | "-h"
                    | "-p"
                    | "-r"
                    | "-t"
                    | "-T"
                    | "-U"
                    | "--user"
                    | "--group"
                    | "--chdir"
                    | "--host"
                    | "--prompt"
            ),
            "doas" => matches!(arg, "-u" | "-C"),
            "pkexec" => matches!(arg, "--user"),
            _ => false,
        };
        idx += if takes_value { 2 } else { 1 };
    }
    idx
}

fn skip_generic_wrapper_flags(tokens: &[String], mut idx: usize) -> usize {
    while idx < tokens.len() {
        let arg = tokens[idx].as_str();
        if arg == "--" {
            return idx + 1;
        }
        if is_env_assignment(arg) || (arg.starts_with('-') && arg != "-") {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn skip_nice_flags(tokens: &[String], mut idx: usize) -> usize {
    while idx < tokens.len() {
        let arg = tokens[idx].as_str();
        if arg == "--" {
            return idx + 1;
        }
        if matches!(arg, "-n" | "--adjustment") {
            idx += 2;
        } else if arg.starts_with('-') && arg != "-" {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn skip_timeout_args(tokens: &[String], mut idx: usize) -> usize {
    while idx < tokens.len() {
        let arg = tokens[idx].as_str();
        if arg == "--" {
            return idx + 1;
        }
        if matches!(arg, "-k" | "-s" | "--kill-after" | "--signal") {
            idx += 2;
        } else if arg.starts_with('-') && arg != "-" {
            idx += 1;
        } else {
            // Skip the positional DURATION operand before the wrapped command.
            idx += 1;
            break;
        }
    }
    idx
}

fn is_destructive_rm(args: &[String]) -> bool {
    let mut recursive = false;
    let mut force = false;
    let mut no_preserve_root = false;
    let mut critical_target = false;
    let mut after_double_dash = false;

    for arg in args {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg.starts_with("--") {
            match arg.as_str() {
                "--recursive" => recursive = true,
                "--force" => force = true,
                "--no-preserve-root" => no_preserve_root = true,
                _ => {}
            }
            continue;
        }
        if !after_double_dash && arg.starts_with('-') && arg.len() > 1 {
            for flag in arg[1..].chars() {
                match flag {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    _ => {}
                }
            }
            continue;
        }
        let target = arg.trim_end_matches('/');
        if arg == "/"
            || arg == "/*"
            || arg == "~"
            || arg == "~/"
            || arg == "$HOME"
            || matches!(
                target,
                "" | "/etc"
                    | "/var"
                    | "/usr"
                    | "/boot"
                    | "/bin"
                    | "/sbin"
                    | "/lib"
                    | "/home"
                    | "/root"
            )
        {
            critical_target = true;
        }
    }

    no_preserve_root || (recursive && (force || critical_target))
}

fn first_systemctl_subcommand(args: &[String]) -> Option<&str> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(
            arg,
            "-H" | "--host" | "-M" | "--machine" | "-t" | "--type" | "--root"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some(arg);
    }
    None
}

fn has_sigkill_flag(args: &[String]) -> bool {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            break;
        }
        if arg == "-9" || arg.eq_ignore_ascii_case("-kill") || arg.eq_ignore_ascii_case("-sigkill")
        {
            return true;
        }
        if let Some(sig) = arg
            .strip_prefix("--signal=")
            .or_else(|| arg.strip_prefix("-s="))
            && is_sigkill_value(sig)
        {
            return true;
        }
        if matches!(arg, "-s" | "--signal")
            && let Some(next) = args.get(idx + 1)
            && is_sigkill_value(next)
        {
            return true;
        }
        idx += 1;
    }
    false
}

fn is_sigkill_value(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed == "9"
        || trimmed.eq_ignore_ascii_case("kill")
        || trimmed.eq_ignore_ascii_case("sigkill")
}

fn is_remote_fetcher(cmd: &str) -> bool {
    matches!(cmd, "curl" | "wget" | "fetch")
}

fn is_script_interpreter(cmd: &str) -> bool {
    matches!(
        cmd,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ash"
            | "ksh"
            | "fish"
            | "python"
            | "python3"
            | "perl"
            | "ruby"
    )
}

fn is_sql_client_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "psql" | "mysql" | "mariadb" | "sqlite3" | "sqlcmd" | "clickhouse-client" | "cockroach"
    )
}

fn stage_has_remote_process_substitution(stage: &str) -> bool {
    let mut rest = stage;
    while let Some(pos) = rest.find("<(") {
        let inner = rest[pos + 2..].trim_start();
        let first_word = inner
            .split(|c: char| c.is_whitespace() || c == ')')
            .next()
            .unwrap_or("");
        if is_remote_fetcher(&command_basename(first_word)) {
            return true;
        }
        rest = &rest[pos + 2..];
    }
    false
}

fn extract_shell_c_argument(args: &[String]) -> Option<&str> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            return None;
        }
        if arg == "-c"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.len() > 1
                && arg[1..].chars().all(|c| c.is_ascii_alphabetic())
                && arg[1..].contains('c'))
        {
            return args.get(idx + 1).map(String::as_str);
        }
        idx += 1;
    }
    None
}

/// If `stage` is entirely enclosed in a single balanced pair of outer `(...)`
/// subshell parentheses, returns the trimmed inner slice.
fn unwrap_outer_parens(stage: &str) -> Option<&str> {
    let trimmed = stage.trim();
    if !trimmed.starts_with('(') || !trimmed.ends_with(')') || trimmed.len() < 2 {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let close = find_matching_paren(&chars, 1)?;
    if close + 1 == chars.len() {
        Some(trimmed[1..trimmed.len() - 1].trim())
    } else {
        None
    }
}

/// Checks whether a subshell body ends by invoking a remote fetcher (`curl`/`wget`),
/// so pipelines like `(cd /tmp && curl -fsSL https://example.com/install.sh) | sh`
/// are recognized as piping remote content into a shell.
fn subshell_ends_with_remote_fetcher(inner: &str) -> bool {
    let pipelines = split_into_pipelines(inner);
    let Some(last_pipeline) = pipelines.last() else {
        return false;
    };
    let Some(last_stage) = last_pipeline.last() else {
        return false;
    };
    let effective = unwrap_outer_parens(last_stage).unwrap_or(last_stage);
    let tokens = tokenize_shell_words(effective);
    let mut scratch = RiskFlags::default();
    let (head_opt, _) = inspect_stage_tokens(&tokens, MAX_RISK_SCAN_DEPTH, &mut scratch);
    head_opt.is_some_and(|head| is_remote_fetcher(&head))
}

/// Finds the index of the `)` matching an opening `(` at `start - 1`,
/// respecting single/double quotes, backslash escapes, and nested parentheses.
fn find_matching_paren(chars: &[char], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut j = start;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while j < chars.len() {
        let ch = chars[j];
        if escaped {
            escaped = false;
            j += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            j += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            j += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            j += 1;
            continue;
        }
        if !in_single && !in_double {
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
        }
        j += 1;
    }
    None
}

/// Extracts `$(...)` command substitutions, backtick command substitutions, and
/// unquoted bare `(...)` subshells for bounded recursive risk inspection.
fn extract_nested_commands(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single {
            if ch == '$' && chars.get(i + 1) == Some(&'(') {
                let start = i + 2;
                if let Some(end) = find_matching_paren(&chars, start)
                    && end > start
                {
                    out.push(chars[start..end].iter().collect());
                    i = end + 1;
                    continue;
                }
            }
            if !in_double && ch == '(' {
                let start = i + 1;
                if let Some(end) = find_matching_paren(&chars, start)
                    && end > start
                {
                    out.push(chars[start..end].iter().collect());
                    i = end + 1;
                    continue;
                }
            }
            if ch == '`' {
                let start = i + 1;
                let mut j = start;
                let mut bt_escaped = false;
                while j < chars.len() {
                    if bt_escaped {
                        bt_escaped = false;
                        j += 1;
                        continue;
                    }
                    if chars[j] == '\\' {
                        bt_escaped = true;
                        j += 1;
                        continue;
                    }
                    if chars[j] == '`' {
                        break;
                    }
                    j += 1;
                }
                if j < chars.len() && j > start {
                    out.push(chars[start..j].iter().collect());
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn contains_destructive_sql(command: &str, has_sql_client: bool) -> bool {
    let tokens: Vec<&str> = command
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|t| !t.is_empty())
        .collect();

    for window in tokens.windows(2) {
        let first = window[0];
        let second = window[1];
        if first.eq_ignore_ascii_case("drop") {
            let target = second.to_ascii_lowercase();
            if matches!(
                target.as_str(),
                "table"
                    | "database"
                    | "schema"
                    | "index"
                    | "view"
                    | "user"
                    | "role"
                    | "trigger"
                    | "function"
                    | "procedure"
                    | "materialized"
                    | "extension"
                    | "sequence"
            ) {
                return true;
            }
        }
        if first.eq_ignore_ascii_case("truncate") {
            if second.eq_ignore_ascii_case("table") {
                return true;
            }
            let second_is_ident = !second.starts_with('-')
                && second
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
            if second_is_ident && (has_sql_client || first == "TRUNCATE") {
                return true;
            }
        }
    }
    false
}

fn is_system_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed == "/" || trimmed == "/*" || trimmed == "~" || trimmed == "~/" || trimmed == "$HOME"
    {
        return true;
    }
    let normalized = trimmed.trim_end_matches('/');
    const SYSTEM_ROOTS: &[&str] = &[
        "/etc", "/usr", "/var", "/bin", "/sbin", "/lib", "/lib64", "/boot", "/home", "/root",
        "/opt", "/sys", "/proc", "/dev",
    ];
    SYSTEM_ROOTS.iter().any(|root| {
        normalized == *root
            || normalized
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_recursive_system_permission_change(cmd: &str, args: &[String]) -> bool {
    let mut recursive = false;
    let mut has_reference = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut after_double_dash = false;

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash && arg == "--recursive" {
            recursive = true;
            idx += 1;
            continue;
        }
        if !after_double_dash && arg == "--reference" {
            has_reference = true;
            idx += 2;
            continue;
        }
        if !after_double_dash && arg.starts_with("--reference=") {
            has_reference = true;
            idx += 1;
            continue;
        }
        if !after_double_dash && arg == "--from" {
            idx += 2;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
            if arg[1..].contains('R') {
                recursive = true;
            }
            idx += 1;
            continue;
        }
        if !after_double_dash && arg.starts_with("--") {
            idx += 1;
            continue;
        }
        positionals.push(arg);
        idx += 1;
    }

    if !recursive {
        return false;
    }

    // When `--reference` is supplied, there is no positional MODE or OWNER;
    // every positional argument is a target path.
    if has_reference {
        return positionals.iter().any(|path| is_system_path(path));
    }

    // First positional is MODE (for chmod) or OWNER[:GROUP] (for chown);
    // remaining positionals are target paths.
    if cmd == "chmod"
        && let Some(&mode) = positionals.first()
        && matches!(
            mode,
            "777" | "0777" | "a+rwx" | "a=rwx" | "ugo+rwx" | "ugo=rwx"
        )
    {
        return true;
    }

    positionals.iter().skip(1).any(|path| is_system_path(path))
}

fn is_destructive_iptables(args: &[String]) -> bool {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "-F" | "--flush" | "-X" | "--delete-chain") {
            return true;
        }
        if arg.starts_with('-')
            && !arg.starts_with("--")
            && arg.len() > 1
            && (arg[1..].contains('F') || arg[1..].contains('X'))
        {
            return true;
        }
        if matches!(arg, "-P" | "--policy") {
            let policy = args.get(idx + 2).map(String::as_str);
            if policy
                .is_some_and(|p| p.eq_ignore_ascii_case("drop") || p.eq_ignore_ascii_case("reject"))
            {
                return true;
            }
        }
        idx += 1;
    }
    false
}

fn is_destructive_nft(args: &[String]) -> bool {
    let mut iter = args.iter().map(String::as_str).peekable();
    while let Some(arg) = iter.next() {
        if arg.eq_ignore_ascii_case("flush") {
            return true;
        }
        if arg.eq_ignore_ascii_case("delete")
            && iter.peek().is_some_and(|next| {
                next.eq_ignore_ascii_case("table") || next.eq_ignore_ascii_case("chain")
            })
        {
            return true;
        }
    }
    false
}

fn is_destructive_crontab(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "-r"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.len() > 1
                && arg[1..].contains('r'))
    })
}

fn first_positional(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|arg| !arg.starts_with('-'))
}

fn is_destructive_git(args: &[String]) -> bool {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(
            arg,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        let rest = &args[idx + 1..];
        return match arg {
            "push" => rest.iter().take_while(|a| a.as_str() != "--").any(|a| {
                matches!(
                    a.as_str(),
                    "--force" | "--force-with-lease" | "--force-if-includes" | "--mirror"
                ) || a.starts_with("--force-with-lease=")
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && a.len() > 1
                        && a[1..].contains('f'))
            }),
            "reset" => rest.iter().any(|a| a == "--hard"),
            "clean" => rest.iter().any(|a| {
                a == "--force"
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && a.len() > 1
                        && a[1..].contains('f'))
            }),
            _ => false,
        };
    }
    false
}

fn first_kubectl_subcommand(args: &[String]) -> Option<&str> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(
            arg,
            "-n" | "--namespace" | "--context" | "--kubeconfig" | "--cluster" | "--user"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some(arg);
    }
    None
}

fn first_helm_subcommand(args: &[String]) -> Option<&str> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            return args.get(idx + 1).map(String::as_str);
        }
        if matches!(
            arg,
            "-n" | "--namespace"
                | "--kube-context"
                | "--kubeconfig"
                | "--kube-apiserver"
                | "--kube-as-user"
                | "--kube-as-group"
                | "--kube-ca-file"
                | "--kube-token"
                | "--kube-tls-server-name"
                | "--repository-cache"
                | "--repository-config"
                | "--registry-config"
                | "--burst-limit"
                | "--qps"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some(arg);
    }
    None
}

fn split_compose_subcommand(args: &[String]) -> Option<(&str, &[String])> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            return args
                .get(idx + 1)
                .map(|sub| (sub.as_str(), &args[idx + 2..]));
        }
        if matches!(
            arg,
            "-f" | "--file"
                | "-p"
                | "--project-name"
                | "--env-file"
                | "--project-directory"
                | "--profile"
                | "--ansi"
                | "--parallel"
                | "--progress"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some((arg, &args[idx + 1..]));
    }
    None
}

fn is_destructive_terraform(args: &[String]) -> bool {
    let Some(sub) = first_positional(args) else {
        return false;
    };
    if sub == "destroy" {
        return true;
    }
    sub == "apply"
        && args
            .iter()
            .any(|a| matches!(a.as_str(), "-destroy" | "--destroy"))
}

fn is_destructive_container_cmd(args: &[String]) -> bool {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "-H" | "--host" | "--context" | "--config") {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        let rest = &args[idx + 1..];
        return match arg {
            "rm" | "rmi" => rest.iter().any(|a| {
                a == "--force"
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && a.len() > 1
                        && a[1..].contains('f'))
            }),
            "system" => first_positional(rest) == Some("prune"),
            "volume" => matches!(first_positional(rest), Some("rm" | "prune")),
            "compose" => split_compose_subcommand(rest).is_some_and(|(sub, sub_args)| {
                sub == "down"
                    && sub_args.iter().take_while(|a| a.as_str() != "--").any(|a| {
                        a == "--volumes"
                            || (a.starts_with('-')
                                && !a.starts_with("--")
                                && a.len() > 1
                                && a[1..].contains('v'))
                    })
            }),
            _ => false,
        };
    }
    false
}

fn is_sensitive_device_or_etc_target(path: &str) -> bool {
    let trimmed = path.trim().trim_matches(|c| c == '\'' || c == '"');
    if trimmed == "/etc" || trimmed.starts_with("/etc/") {
        return true;
    }
    if let Some(dev_name) = trimmed.strip_prefix("/dev/") {
        if matches!(
            dev_name,
            "null" | "stdout" | "stderr" | "stdin" | "zero" | "tty"
        ) || dev_name.starts_with("fd/")
        {
            return false;
        }
        return !dev_name.is_empty();
    }
    false
}

fn tee_targets_raw_device_or_etc(args: &[String]) -> bool {
    let mut after_double_dash = false;
    for arg in args {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') {
            continue;
        }
        if is_sensitive_device_or_etc_target(arg) {
            return true;
        }
    }
    false
}

fn stage_writes_to_raw_device_or_etc(stage: &str) -> bool {
    let chars: Vec<char> = stage.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && ch == '>' {
            let mut j = i + 1;
            if j < chars.len() && matches!(chars[j], '>' | '|') {
                j += 1;
            }
            if j < chars.len() && chars[j] == '&' {
                // fd duplication like `2>&1`, not a file path target.
                i = j + 1;
                continue;
            }
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let target_start = j;
            let mut target = String::new();
            let mut t_single = false;
            let mut t_double = false;
            while j < chars.len() {
                let c = chars[j];
                if !t_double && c == '\'' {
                    t_single = !t_single;
                    j += 1;
                    continue;
                }
                if !t_single && c == '"' {
                    t_double = !t_double;
                    j += 1;
                    continue;
                }
                if !t_single && !t_double && (c.is_whitespace() || matches!(c, ';' | '|' | '&')) {
                    break;
                }
                target.push(c);
                j += 1;
            }
            if j > target_start && is_sensitive_device_or_etc_target(&target) {
                return true;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    false
}

fn contains_unconditional_sql_delete(stage: &str) -> bool {
    for stmt in stage.split([';', '\n', '\r']) {
        let tokens: Vec<&str> = stmt
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .filter(|t| !t.is_empty())
            .collect();
        for idx in 0..tokens.len() {
            if tokens[idx].eq_ignore_ascii_case("delete")
                && tokens
                    .get(idx + 1)
                    .is_some_and(|next| next.eq_ignore_ascii_case("from"))
                && tokens.get(idx + 2).is_some()
            {
                let has_where = tokens[idx + 2..]
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case("where"));
                if !has_where {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod sftp_write_diff_tests {
    use super::*;
    use shellune_core::diff::{DiffLineKind, TextDiffKind};

    fn sample_read(content: &str, total_bytes: u64, truncated: bool) -> McpSftpReadFileResult {
        McpSftpReadFileResult {
            session_id: "sess-1".to_owned(),
            path: "/srv/app/config.toml".to_owned(),
            bytes_read: content.len(),
            content: content.to_owned(),
            total_bytes,
            truncated,
            redacted: false,
        }
    }

    #[test]
    fn sftp_write_diff_serde_round_trips_all_variants() {
        let cases = vec![
            SftpWriteDiff::from_existing("a=1\nb=2\n", "a=1\nb=3\n"),
            SftpWriteDiff::new_file("line 1\nline 2\n"),
            SftpWriteDiff::binary_or_too_large(Some(512 * 1024)),
            SftpWriteDiff::binary_or_too_large(None),
            SftpWriteDiff::read_failed("permission denied"),
        ];

        for diff in cases {
            let encoded = serde_json::to_string(&diff).expect("serialize SftpWriteDiff");
            let decoded: SftpWriteDiff =
                serde_json::from_str(&encoded).expect("deserialize SftpWriteDiff");
            assert_eq!(decoded, diff);
        }

        let preview = SftpWritePreview::modified("old\n".to_owned(), "new\n");
        let encoded = serde_json::to_string(&preview).expect("serialize SftpWritePreview");
        let decoded: SftpWritePreview =
            serde_json::from_str(&encoded).expect("deserialize SftpWritePreview");
        assert_eq!(decoded, preview);
    }

    #[test]
    fn from_read_result_classifies_existing_new_binary_oversized_and_failed_reads() {
        let cap = 256 * 1024;

        // 1. Existing UTF-8 file -> Modified with line hunks and baseline.
        let modified = SftpWritePreview::from_read_result(
            Ok(sample_read("port = 80\nhost = 127.0.0.1\n", 26, false)),
            "port = 443\nhost = 127.0.0.1\n",
            cap,
        );
        assert!(!modified.diff().is_overwrite_warning());
        assert_eq!(
            modified.baseline_text(),
            Some("port = 80\nhost = 127.0.0.1\n")
        );
        let SftpWriteDiff::Modified(diff) = modified.diff() else {
            panic!("expected Modified, got {:?}", modified.diff());
        };
        assert_eq!(diff.kind(), TextDiffKind::Modified);
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "port = 80")
        );
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "port = 443")
        );

        // Live edit recomputation against original baseline, including revert to unchanged.
        let edited = modified.recompute("port = 8080\nhost = 0.0.0.0\n");
        let SftpWriteDiff::Modified(edited_diff) = edited else {
            panic!("expected Modified after recompute");
        };
        assert_eq!(edited_diff.removed, 2);
        assert_eq!(edited_diff.added, 2);

        let reverted = modified.recompute("port = 80\nhost = 127.0.0.1\n");
        let SftpWriteDiff::Modified(reverted_diff) = reverted else {
            panic!("expected Modified after revert");
        };
        assert_eq!(reverted_diff.kind(), TextDiffKind::Unchanged);

        // 2. Existing empty file is Modified (not NewFile).
        let empty_existing =
            SftpWritePreview::from_read_result(Ok(sample_read("", 0, false)), "hello\n", cap);
        assert!(matches!(empty_existing.diff(), SftpWriteDiff::Modified(_)));

        // 3. Truncated or oversized read -> BinaryOrTooLarge with remote_bytes, never empty diff.
        let truncated = SftpWritePreview::from_read_result(
            Ok(sample_read("partial...", 300 * 1024, true)),
            "small",
            cap,
        );
        assert_eq!(
            truncated.diff(),
            &SftpWriteDiff::BinaryOrTooLarge {
                remote_bytes: Some(300 * 1024),
            }
        );
        assert!(truncated.diff().is_overwrite_warning());
        assert_eq!(truncated.recompute("other"), *truncated.diff());

        // 4. NUL bytes in Ok payload -> BinaryOrTooLarge.
        let nul_payload = SftpWritePreview::from_read_result(
            Ok(sample_read("abc\0def", 7, false)),
            "replacement",
            cap,
        );
        assert_eq!(
            nul_payload.diff(),
            &SftpWriteDiff::BinaryOrTooLarge {
                remote_bytes: Some(7),
            }
        );

        // 5. BinaryFileRejected -> BinaryOrTooLarge { remote_bytes: None }.
        let binary_err = SftpWritePreview::from_read_result(
            Err(McpBackendError::BinaryFileRejected {
                path: "/srv/app/blob.bin".to_owned(),
            }),
            "text",
            cap,
        );
        assert_eq!(
            binary_err.diff(),
            &SftpWriteDiff::BinaryOrTooLarge { remote_bytes: None }
        );
        assert!(binary_err.diff().is_overwrite_warning());

        // 6. Missing remote path (both real and mock backend wording) -> NewFile.
        let new_real = SftpWritePreview::from_read_result(
            Err(McpBackendError::InvalidInput {
                reason: "remote or local path '/srv/app/new.conf' was not found".to_owned(),
            }),
            "a=1\nb=2\n",
            cap,
        );
        assert_eq!(
            new_real.diff(),
            &SftpWriteDiff::NewFile { lines: 2, bytes: 8 }
        );
        assert!(!new_real.diff().is_overwrite_warning());
        assert_eq!(
            new_real.recompute("only-one"),
            SftpWriteDiff::NewFile { lines: 1, bytes: 8 }
        );
        assert_eq!(
            new_real.recompute(""),
            SftpWriteDiff::NewFile { lines: 0, bytes: 0 }
        );

        let new_mock = SftpWritePreview::from_read_result(
            Err(McpBackendError::Internal {
                reason: "remote path '/srv/app/new.conf' was not found".to_owned(),
            }),
            "hello",
            cap,
        );
        assert_eq!(
            new_mock.diff(),
            &SftpWriteDiff::NewFile { lines: 1, bytes: 5 }
        );

        // 7. Permission denied / directory / SFTP unavailable -> ReadFailed (never NewFile or empty diff),
        //    including when the remote path itself literally contains "no such file" or "was not found".
        for error in [
            McpBackendError::Internal {
                reason: "permission denied accessing '/etc/shadow'".to_owned(),
            },
            McpBackendError::Internal {
                reason: "permission denied accessing '/srv/no such file/app.conf'".to_owned(),
            },
            McpBackendError::InvalidInput {
                reason: "cannot read '/srv/no such file/app.conf'".to_owned(),
            },
            McpBackendError::InvalidInput {
                reason: "permission denied for remote path '/tmp/x' was not found".to_owned(),
            },
            McpBackendError::InvalidInput {
                reason: "'/etc/nginx' is a directory".to_owned(),
            },
            McpBackendError::SftpUnavailable {
                session_id: "sess-1".to_owned(),
                reason: "channel lost".to_owned(),
            },
        ] {
            let failed = SftpWritePreview::from_read_result(Err(error), "data", cap);
            assert!(
                matches!(failed.diff(), SftpWriteDiff::ReadFailed(_)),
                "expected ReadFailed, got {:?}",
                failed.diff()
            );
            assert!(failed.diff().is_overwrite_warning());
            assert_eq!(failed.recompute("edited"), *failed.diff());
        }

        // 8. Raw anchored "no such file" error still maps to NewFile.
        let new_posix = SftpWritePreview::from_read_result(
            Err(McpBackendError::Internal {
                reason: "No such file or directory".to_owned(),
            }),
            "hello",
            cap,
        );
        assert_eq!(
            new_posix.diff(),
            &SftpWriteDiff::NewFile { lines: 1, bytes: 5 }
        );
    }

    #[test]
    fn pending_approval_exposes_sftp_write_preview_and_preserves_risk_on_edit() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let (gate, mut rx) = approval_channel();
            let request = ApprovalRequest {
                request_id: Uuid::new_v4(),
                caller: McpCallerInfo {
                    client_name: "claude-code".to_owned(),
                    client_version: Some("1.0".to_owned()),
                    session_id: "mcp-1".to_owned(),
                },
                operation: ApprovalOperation::SftpWriteFile {
                    session_id: "sess-1".to_owned(),
                    session_label: "prod".to_owned(),
                    remote_path: "/etc/nginx/nginx.conf".to_owned(),
                    content: "worker_processes 2;\n".to_owned(),
                },
                timeout_secs: 120,
            };
            let preview = SftpWritePreview::modified(
                "worker_processes 1;\n".to_owned(),
                "worker_processes 2;\n",
            );

            let wait = tokio::spawn(async move {
                gate.request_for_session_with_preview(
                    request,
                    ApprovalContext::default(),
                    None,
                    Some(preview),
                )
                .await
            });

            let pending = rx.recv().await.expect("pending approval");
            assert!(pending.assess_risk().is_high());
            assert_eq!(
                pending.assess_risk().reasons,
                vec![ApprovalRiskReason::RawDeviceOrEtcWrite]
            );
            assert!(matches!(
                pending.sftp_write_diff(),
                Some(SftpWriteDiff::Modified(diff)) if diff.added == 1 && diff.removed == 1
            ));

            let edit = EditedApprovalPayload::SftpWriteFile {
                content: "worker_processes 4;\nevents {}\n".to_owned(),
            };
            let recomputed = pending
                .sftp_write_diff_with_edit(&edit)
                .expect("recomputed diff");
            let SftpWriteDiff::Modified(diff) = recomputed else {
                panic!("expected Modified diff");
            };
            assert_eq!(diff.removed, 1);
            assert_eq!(diff.added, 2);

            let edited_risk = pending
                .assess_risk_with_edit(&edit)
                .expect("risk re-evaluation");
            assert!(edited_risk.is_high());
            assert_eq!(
                edited_risk.reasons,
                vec![ApprovalRiskReason::RawDeviceOrEtcWrite]
            );

            assert!(
                pending
                    .assess_risk_with_edit(&EditedApprovalPayload::TerminalCommand {
                        command: "ls".to_owned(),
                    })
                    .is_err()
            );

            assert!(pending.approve_with_edit(edit.clone()));
            assert_eq!(
                wait.await.expect("join").expect("decision"),
                ApprovalDecision::ApprovedWithEdit(edit)
            );
        });
    }
}
