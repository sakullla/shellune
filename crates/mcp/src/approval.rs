//! Interactive human-approval gate for all MCP write and command-execution tools (R8, R10).
//!
//! Every mutating tool call (`insert_terminal_text`, `execute_terminal_command`,
//! `create_note`, `append_note`) constructs an [`ApprovalRequest`] carrying the
//! caller identity, operation kind, target, and full payload, then awaits a
//! human decision through [`ApprovalGate`]. There is no auto-approve bypass (R10).

use std::future::Future;
use std::pin::Pin;

use futures_channel::oneshot;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::error::ApprovalError;

/// Boxed `Send` future alias used across object-safe async traits in this crate.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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

/// Exact operation and full payload shown to the user before approval (R8).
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
    /// Append Markdown text to an existing Runbook note.
    AppendNote {
        /// Target note identifier.
        note_id: String,
        /// Current title of the target note.
        note_title: String,
        /// Full Markdown text that will be appended.
        addition: String,
    },
}

impl ApprovalOperation {
    /// MCP tool name associated with this operation.
    #[must_use]
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::InsertTerminalText { .. } => "insert_terminal_text",
            Self::ExecuteTerminalCommand { .. } => "execute_terminal_command",
            Self::CreateNote { .. } => "create_note",
            Self::AppendNote { .. } => "append_note",
        }
    }

    /// Short human-readable target summary (session label or note title).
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
            Self::AppendNote {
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
        }
    }

    /// Full content body shown for review in the approval dialog/banner.
    #[must_use]
    pub fn full_content(&self) -> &str {
        match self {
            Self::InsertTerminalText { text, .. } => text,
            Self::ExecuteTerminalCommand { command, .. } => command,
            Self::CreateNote { body, .. } => body,
            Self::AppendNote { addition, .. } => addition,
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
    /// The user explicitly approved this single call.
    Approved,
    /// The user explicitly rejected this call.
    Denied {
        /// Optional explanation supplied by the UI.
        reason: Option<String>,
    },
}

/// Async boundary used by [`crate::McpServer`] to request interactive user
/// approval before executing any mutating tool.
pub trait ApprovalGate: Send + Sync + 'static {
    /// Submits `request` and awaits the user's decision.
    fn request_approval(
        &self,
        request: ApprovalRequest,
    ) -> BoxFuture<'_, Result<ApprovalDecision, ApprovalError>>;
}

/// One live approval prompt waiting for a decision from the Shellune UI.
///
/// Dropping a [`PendingApproval`] without calling [`Self::approve`] or
/// [`Self::deny`] automatically rejects the waiting MCP request so no caller
/// ever hangs indefinitely.
#[derive(Debug)]
pub struct PendingApproval {
    request: ApprovalRequest,
    responder: Option<oneshot::Sender<ApprovalDecision>>,
}

impl PendingApproval {
    /// The approval prompt details to render in the Shellune window.
    #[must_use]
    pub fn request(&self) -> &ApprovalRequest {
        &self.request
    }

    /// Unique identifier of this pending approval.
    #[must_use]
    pub fn request_id(&self) -> Uuid {
        self.request.request_id
    }

    /// Whether the waiting MCP call has already timed out or been cancelled
    /// (for example because the MCP Server was turned off).
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.responder
            .as_ref()
            .is_none_or(oneshot::Sender::is_canceled)
    }

    /// Approves this single operation. Returns `false` if the request already
    /// timed out or was cancelled before the click arrived.
    pub fn approve(mut self) -> bool {
        self.responder
            .take()
            .is_some_and(|tx| tx.send(ApprovalDecision::Approved).is_ok())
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
        let tx = self.tx.clone();
        Box::pin(async move {
            let (responder, rx) = oneshot::channel();
            let pending = PendingApproval {
                request,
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

/// Creates a paired [`ChannelApprovalGate`] (passed to [`crate::McpServer`])
/// and [`ApprovalReceiver`] (polled by the Shellune window).
#[must_use]
pub fn approval_channel() -> (ChannelApprovalGate, ApprovalReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    (ChannelApprovalGate { tx }, ApprovalReceiver { rx })
}
