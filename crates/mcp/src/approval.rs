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

// ---------------------------------------------------------------------------
// Deterministic high-risk command classifier (R8, R10).
// Purely advisory for UI warning prominence — never bypasses human approval.
// ---------------------------------------------------------------------------

/// Advisory risk level shown alongside an interactive approval prompt (R8).
///
/// Even [`Self::Standard`] operations require explicit per-call human approval
/// in the Shellune window; there is no auto-approve bypass (R10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalRiskLevel {
    /// Standard interactive approval prompt.
    Standard,
    /// Elevated warning highlighting privileged, destructive, remote-script,
    /// or multi-line command execution.
    High,
}

/// Specific deterministic risk pattern matched by [`assess_approval_risk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalRiskReason {
    /// Privilege escalation (`sudo`, `su`, `doas`, `pkexec`).
    PrivilegeEscalation,
    /// Destructive filesystem or block-device command (`rm -rf`, `mkfs`, `dd`, `shred`, `wipefs`).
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
///
/// Only [`ApprovalOperation::ExecuteTerminalCommand`] can be flagged as
/// [`ApprovalRiskLevel::High`]; draft insertions and Runbook note writes always
/// assess as [`ApprovalRiskLevel::Standard`] while still requiring explicit
/// human approval.
#[must_use]
pub fn assess_approval_risk(operation: &ApprovalOperation) -> ApprovalRiskAssessment {
    let ApprovalOperation::ExecuteTerminalCommand { command, .. } = operation else {
        return ApprovalRiskAssessment {
            level: ApprovalRiskLevel::Standard,
            reasons: Vec::new(),
        };
    };

    let mut flags = RiskFlags::default();
    let trimmed = command.trim_end_matches(['\r', '\n']);
    if trimmed.contains('\n') || trimmed.contains('\r') {
        flags.multiline_script = true;
    }

    scan_command_risk(trimmed, 0, &mut flags);
    flags.into_assessment()
}

#[derive(Default)]
struct RiskFlags {
    privilege_escalation: bool,
    destructive_filesystem: bool,
    system_power_control: bool,
    service_or_process_disruption: bool,
    remote_pipe_to_shell: bool,
    destructive_sql: bool,
    multiline_script: bool,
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
        let level = if reasons.is_empty() {
            ApprovalRiskLevel::Standard
        } else {
            ApprovalRiskLevel::High
        };
        ApprovalRiskAssessment { level, reasons }
    }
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
