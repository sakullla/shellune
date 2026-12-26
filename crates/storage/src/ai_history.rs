//! Device-local AI conversation history (`ai_history.json`, R4, R5, R9, R11).
//!
//! Conversation transcripts stay strictly on this machine and are deliberately
//! excluded from `DATA_FILES`, [`crate::LocalState`], [`crate::SharedData`],
//! portable backups, and WebDAV sync.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::{AiProviderId, MAX_AI_MODEL_CHARS};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the device-local AI history file inside the data directory.
pub const FILE_NAME: &str = "ai_history.json";

/// Format version written for `ai_history.json`.
pub const AI_HISTORY_FORMAT_VERSION: u32 = 1;

/// Maximum number of retained conversations (threads) per machine.
pub const MAX_AI_CONVERSATIONS: usize = 200;

/// Maximum number of messages kept per conversation.
pub const MAX_AI_MESSAGES_PER_CONVERSATION: usize = 200;

/// Maximum characters per stored message.
pub const MAX_AI_MESSAGE_CHARS: usize = 64_000;

/// Maximum characters for a user-chosen thread title.
pub const MAX_AI_THREAD_TITLE_CHARS: usize = 120;

/// Maximum number of attached context labels recorded per user message.
pub const MAX_AI_CONTEXT_LABELS: usize = 32;

/// Maximum characters per attached context label.
pub const MAX_AI_CONTEXT_LABEL_CHARS: usize = 120;

/// Maximum characters for a stored finish reason string.
pub const MAX_AI_FINISH_REASON_CHARS: usize = 64;

/// Maximum number of stored tool call records per assistant message.
pub const MAX_AI_TOOL_RECORDS: usize = 32;

/// Maximum characters for a stored tool name or target label.
pub const MAX_AI_TOOL_LABEL_CHARS: usize = 128;

/// Maximum characters for a stored tool status label.
pub const MAX_AI_TOOL_STATUS_CHARS: usize = 64;

/// Maximum characters for a stored redacted tool input or result summary.
pub const MAX_AI_TOOL_SUMMARY_CHARS: usize = 2_000;

/// Maximum number of tracked steps in one stored AI execution plan (R6).
pub const MAX_AI_PLAN_STEPS: usize = 32;

/// Maximum characters for a stored execution plan or step title (R6).
pub const MAX_AI_PLAN_TITLE_CHARS: usize = 160;

/// Maximum characters for a stored execution plan step summary (R6).
pub const MAX_AI_PLAN_SUMMARY_CHARS: usize = 512;

const AUTO_TITLE_MAX_CHARS: usize = 60;

const LABEL: &str = "AI conversation history";

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn new_thread_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    // RFC 4122 version 4 UUID bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "thread:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.chars().count() > max_chars {
        trimmed.chars().take(max_chars).collect()
    } else {
        trimmed.to_owned()
    }
}

fn clamp_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() > max_chars {
        raw.chars().take(max_chars).collect()
    } else {
        raw.to_owned()
    }
}

fn normalize_tool_record(mut record: AiStoredToolRecord) -> Option<AiStoredToolRecord> {
    record.tool_name = sanitize_single_line(&record.tool_name, MAX_AI_TOOL_LABEL_CHARS);
    record.status = sanitize_single_line(&record.status, MAX_AI_TOOL_STATUS_CHARS);
    if record.tool_name.is_empty() || record.status.is_empty() {
        return None;
    }
    record.target = record
        .target
        .map(|value| sanitize_single_line(&value, MAX_AI_TOOL_LABEL_CHARS))
        .filter(|value| !value.is_empty());
    record.input_summary = record
        .input_summary
        .map(|value| clamp_chars(&value, MAX_AI_TOOL_SUMMARY_CHARS))
        .filter(|value| !value.is_empty());
    record.result_summary = record
        .result_summary
        .map(|value| clamp_chars(&value, MAX_AI_TOOL_SUMMARY_CHARS))
        .filter(|value| !value.is_empty());
    Some(record)
}

fn normalize_plan_step(mut step: AiPlanStep) -> Option<AiPlanStep> {
    step.call_id = step
        .call_id
        .map(|value| sanitize_single_line(&value, MAX_AI_TOOL_LABEL_CHARS))
        .filter(|value| !value.is_empty());
    step.tool_name = sanitize_single_line(&step.tool_name, MAX_AI_TOOL_LABEL_CHARS);
    step.title = sanitize_single_line(&step.title, MAX_AI_PLAN_TITLE_CHARS);
    if step.tool_name.is_empty() || step.title.is_empty() {
        return None;
    }
    step.summary = step
        .summary
        .map(|value| clamp_chars(&value, MAX_AI_PLAN_SUMMARY_CHARS))
        .filter(|value| !value.is_empty());
    Some(step)
}

fn normalize_execution_plan(mut plan: AiExecutionPlan) -> Option<AiExecutionPlan> {
    plan.title = plan
        .title
        .map(|value| sanitize_single_line(&value, MAX_AI_PLAN_TITLE_CHARS))
        .filter(|value| !value.is_empty());
    plan.steps = plan
        .steps
        .into_iter()
        .filter_map(normalize_plan_step)
        .take(MAX_AI_PLAN_STEPS)
        .collect();
    (!plan.steps.is_empty()).then_some(plan)
}

fn normalize_message(mut message: AiHistoryMessage) -> AiHistoryMessage {
    if message.content.chars().count() > MAX_AI_MESSAGE_CHARS {
        message.content = message.content.chars().take(MAX_AI_MESSAGE_CHARS).collect();
    }
    if !message.context_labels.is_empty() {
        let mut cleaned =
            Vec::with_capacity(message.context_labels.len().min(MAX_AI_CONTEXT_LABELS));
        for label in message.context_labels {
            let norm = sanitize_single_line(&label, MAX_AI_CONTEXT_LABEL_CHARS);
            if !norm.is_empty() {
                cleaned.push(norm);
                if cleaned.len() >= MAX_AI_CONTEXT_LABELS {
                    break;
                }
            }
        }
        message.context_labels = cleaned;
    }
    message.model = message
        .model
        .map(|m| sanitize_single_line(&m, MAX_AI_MODEL_CHARS))
        .filter(|m| !m.is_empty());
    message.finish_reason = message
        .finish_reason
        .map(|r| sanitize_single_line(&r, MAX_AI_FINISH_REASON_CHARS))
        .filter(|r| !r.is_empty());
    if !message.tool_records.is_empty() {
        message.tool_records = message
            .tool_records
            .into_iter()
            .filter_map(normalize_tool_record)
            .take(MAX_AI_TOOL_RECORDS)
            .collect();
    }
    message.plan = message.plan.and_then(normalize_execution_plan);
    message
}

/// Speaker role in a stored AI conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiMessageRole {
    /// Prompt written by the user.
    User,
    /// Response streamed from the model.
    Assistant,
}

/// Non-sensitive usage counts stored alongside an assistant reply (R2, R4).
///
/// Field names intentionally avoid sensitive key names checked by storage's `SECRET_KEYS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiStoredUsage {
    /// Prompt / input unit count.
    #[serde(default)]
    pub input_units: u64,
    /// Completion / output unit count.
    #[serde(default)]
    pub output_units: u64,
    /// Total unit count.
    #[serde(default)]
    pub total_units: u64,
}

/// Redacted summary of one internal tool invocation executed during an assistant turn (R3, R4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiStoredToolRecord {
    /// Invoked internal tool name.
    pub tool_name: String,
    /// Optional target description (host name, session label, note title, path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Execution disposition (e.g. `"ok"`, `"denied"`, `"error"`, `"cancelled"`).
    pub status: String,
    /// Optional redacted summary of tool arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_summary: Option<String>,
    /// Optional redacted summary of tool output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// Whether sensitive patterns were scrubbed before persisting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub redacted: bool,
    /// Optional elapsed wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Lifecycle state of one step inside a stored multi-step AI execution plan (R6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiPlanStepStatus {
    /// Queued and not yet started.
    #[default]
    Pending,
    /// Currently executing.
    Running,
    /// Waiting for explicit user approval.
    AwaitingApproval,
    /// Finished successfully.
    Completed,
    /// Explicitly denied by the user or policy.
    Denied,
    /// Failed during validation or execution.
    Failed,
    /// Not executed because remaining steps were cancelled or an earlier step aborted.
    Skipped,
}

/// One tracked step inside a stored multi-step AI execution plan (R6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiPlanStep {
    /// Optional tool call identifier correlating this step with an assistant tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Invoked tool name for this step.
    pub tool_name: String,
    /// Short single-line summary of the step's intent.
    pub title: String,
    /// Current or final step lifecycle state.
    #[serde(default)]
    pub status: AiPlanStepStatus,
    /// Optional bounded redacted outcome or failure summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Collapsible multi-step execution plan recorded alongside an assistant reply (R6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiExecutionPlan {
    /// Optional short heading summarizing the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Ordered execution steps.
    #[serde(default)]
    pub steps: Vec<AiPlanStep>,
    /// Whether the user cancelled remaining unexecuted steps.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancelled_remaining: bool,
}

/// One persisted message inside a local AI conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHistoryMessage {
    /// Stable monotonic per-conversation message identifier (R4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// Speaker role.
    pub role: AiMessageRole,
    /// Message text (never contains raw API keys).
    pub content: String,
    /// Creation timestamp in seconds since the Unix epoch.
    #[serde(default)]
    pub created_unix: u64,
    /// Whether this assistant message was cancelled mid-stream.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancelled: bool,
    /// Short summary labels of explicit context chips attached to this turn (R4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_labels: Vec<String>,
    /// Actual generating model identifier stamped onto an assistant reply (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Provider finish/stop reason for this reply (e.g. `"stop"`, `"length"`, `"tool_calls"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Usage counts reported for this reply, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AiStoredUsage>,
    /// Redacted summaries of internal tool calls executed during this turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_records: Vec<AiStoredToolRecord>,
    /// Bounded reasoning/thinking text captured for this assistant reply, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Optional structured multi-step execution plan recorded for this assistant reply (R6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<AiExecutionPlan>,
}

impl AiHistoryMessage {
    /// Creates a message with the given role, content, and timestamp.
    #[must_use]
    pub fn new(role: AiMessageRole, content: impl Into<String>, created_unix: u64) -> Self {
        Self {
            id: None,
            role,
            content: content.into(),
            created_unix,
            cancelled: false,
            context_labels: Vec::new(),
            model: None,
            finish_reason: None,
            usage: None,
            tool_records: Vec::new(),
            thinking: None,
            plan: None,
        }
    }

    /// Creates a user turn with no attached context labels.
    #[must_use]
    pub fn user(content: impl Into<String>, created_unix: u64) -> Self {
        Self::new(AiMessageRole::User, content, created_unix)
    }

    /// Creates an assistant turn.
    #[must_use]
    pub fn assistant(content: impl Into<String>, created_unix: u64, cancelled: bool) -> Self {
        let mut msg = Self::new(AiMessageRole::Assistant, content, created_unix);
        msg.cancelled = cancelled;
        msg
    }

    /// Assigns an explicit stable message identifier.
    #[must_use]
    pub const fn with_id(mut self, id: u64) -> Self {
        self.id = Some(id);
        self
    }

    /// Attaches summary labels of explicit context chips sent with this turn.
    #[must_use]
    pub fn with_context_labels(
        mut self,
        labels: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.context_labels = labels.into_iter().map(Into::into).collect();
        self
    }

    /// Stamps the model identifier that generated this assistant reply.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Stamps the provider finish reason on this assistant reply.
    #[must_use]
    pub fn with_finish_reason(mut self, finish_reason: impl Into<String>) -> Self {
        self.finish_reason = Some(finish_reason.into());
        self
    }

    /// Stamps non-sensitive usage counts on this assistant reply.
    #[must_use]
    pub const fn with_usage(mut self, usage: AiStoredUsage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attaches redacted tool invocation records to this assistant reply.
    #[must_use]
    pub fn with_tool_records(mut self, tool_records: Vec<AiStoredToolRecord>) -> Self {
        self.tool_records = tool_records;
        self
    }

    /// Attaches bounded reasoning/thinking text to this assistant reply.
    #[must_use]
    pub fn with_thinking(mut self, thinking: impl Into<String>) -> Self {
        const MAX_STORED_THINKING_CHARS: usize = 16_000;
        let text = thinking.into();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.thinking = None;
        } else if trimmed.chars().count() > MAX_STORED_THINKING_CHARS {
            let bounded: String = trimmed.chars().take(MAX_STORED_THINKING_CHARS).collect();
            self.thinking = Some(format!("{bounded}…"));
        } else {
            self.thinking = Some(trimmed.to_owned());
        }
        self
    }

    /// Attaches a structured multi-step execution plan to this assistant reply (R6).
    #[must_use]
    pub fn with_plan(mut self, plan: AiExecutionPlan) -> Self {
        self.plan = normalize_execution_plan(plan);
        self
    }
}

/// One session- or workspace-scoped local AI conversation thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConversation {
    /// Stable conversation identifier (e.g. `"global"`, `"host:<uuid>"`,
    /// `"session:<uuid>"`, or `"thread:<uuid>"`).
    pub id: String,
    /// Optional scope key this thread belongs to (`"global"`, `"host:<uuid>"`,
    /// or `"session:<uuid>"`). Absent for v0.4.56 entries, where `id` is the scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Optional user-assigned thread title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Last used provider id, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<AiProviderId>,
    /// Last selected model identifier for this conversation (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Persisted assistant mode (`Some(true)` = Troubleshooting Assistant, `Some(false)` = Pure Chat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_mode: Option<bool>,
    /// Monotonic generator for stable per-message IDs within this conversation (R4).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub next_message_id: u64,
    /// Last update timestamp in seconds since the Unix epoch.
    #[serde(default)]
    pub updated_unix: u64,
    /// Ordered messages, oldest first.
    #[serde(default)]
    pub messages: Vec<AiHistoryMessage>,
}

impl AiConversation {
    /// Effective scope key for this conversation, falling back to `self.id`
    /// for v0.4.56 entries without an explicit `scope`.
    #[must_use]
    pub fn effective_scope(&self) -> &str {
        self.scope.as_deref().unwrap_or(self.id.as_str())
    }

    /// Next monotonic message id that is strictly greater than all existing message ids
    /// and at least `self.messages.len()` for legacy v0.6.2 conversations.
    #[must_use]
    pub fn effective_next_message_id(&self) -> u64 {
        let max_existing_next = self
            .messages
            .iter()
            .filter_map(|msg| msg.id)
            .max()
            .map_or(0, |id| id.saturating_add(1));
        self.next_message_id
            .max(self.messages.len() as u64)
            .max(max_existing_next)
    }

    /// Stable message id for the message at `index`, falling back to `index as u64`
    /// for legacy messages that predate explicit message ids.
    #[must_use]
    pub fn message_id_at(&self, index: usize) -> Option<u64> {
        self.messages
            .get(index)
            .map(|msg| msg.id.unwrap_or(index as u64))
    }

    fn ensure_backfilled_message_ids(&mut self) {
        let mut cursor = 0u64;
        for msg in &mut self.messages {
            if let Some(existing) = msg.id {
                cursor = cursor.max(existing.saturating_add(1));
            } else {
                msg.id = Some(cursor);
                cursor = cursor.saturating_add(1);
            }
        }
        self.next_message_id = self.next_message_id.max(cursor);
    }

    /// Human-readable thread title: the explicit user title when set, otherwise
    /// an excerpt of the first non-empty user message, or `None` for an empty untitled thread.
    #[must_use]
    pub fn display_title(&self) -> Option<String> {
        if let Some(title) = self.title.as_deref() {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        let first_user = self
            .messages
            .iter()
            .find(|msg| msg.role == AiMessageRole::User && !msg.content.trim().is_empty())?;
        let first_line = first_user
            .content
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(&first_user.content);
        let collapsed = sanitize_single_line(first_line, AUTO_TITLE_MAX_CHARS + 1);
        if collapsed.is_empty() {
            return None;
        }
        if collapsed.chars().count() > AUTO_TITLE_MAX_CHARS {
            let mut truncated: String = collapsed.chars().take(AUTO_TITLE_MAX_CHARS - 1).collect();
            truncated.push('…');
            Some(truncated)
        } else {
            Some(collapsed)
        }
    }
}

/// Device-local AI conversation history document (`ai_history.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHistoryBook {
    version: u32,
    #[serde(default)]
    conversations: Vec<AiConversation>,
}

impl Default for AiHistoryBook {
    fn default() -> Self {
        Self::new()
    }
}

impl AiHistoryBook {
    /// An empty local history book at the current format version.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: AI_HISTORY_FORMAT_VERSION,
            conversations: Vec::new(),
        }
    }

    /// Format version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every stored conversation.
    #[must_use]
    pub fn conversations(&self) -> &[AiConversation] {
        &self.conversations
    }

    /// Whether no conversations are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.conversations.is_empty()
    }

    /// Looks up one conversation by its id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AiConversation> {
        self.conversations.iter().find(|conv| conv.id == id)
    }

    /// Lists all conversation threads belonging to `scope`, newest-updated first.
    #[must_use]
    pub fn threads_for_scope(&self, scope: &str) -> Vec<&AiConversation> {
        let mut indexed: Vec<(usize, &AiConversation)> = self
            .conversations
            .iter()
            .enumerate()
            .filter(|(_, conv)| conv.effective_scope() == scope)
            .collect();
        indexed.sort_by(|(idx_a, a), (idx_b, b)| {
            b.updated_unix
                .cmp(&a.updated_unix)
                .then_with(|| idx_b.cmp(idx_a))
        });
        indexed.into_iter().map(|(_, conv)| conv).collect()
    }

    /// Creates a new empty conversation thread bound to `scope` with a unique
    /// `"thread:<uuid>"` id and returns that id.
    pub fn create_thread(&mut self, scope: impl Into<String>, now_unix: u64) -> String {
        let scope = scope.into();
        let trimmed_scope = scope.trim();
        let normalized_scope = if trimmed_scope.is_empty() {
            "global".to_owned()
        } else {
            trimmed_scope.to_owned()
        };
        let mut id = new_thread_id();
        while self.conversations.iter().any(|conv| conv.id == id) {
            id = new_thread_id();
        }
        self.conversations.push(AiConversation {
            id: id.clone(),
            scope: Some(normalized_scope),
            title: None,
            provider_id: None,
            model: None,
            assistant_mode: None,
            next_message_id: 0,
            updated_unix: now_unix,
            messages: Vec::new(),
        });
        self.evict_excess(&id);
        id
    }

    /// Updates the persisted `(provider_id, model)` selection for conversation `id`.
    pub fn set_conversation_model(
        &mut self,
        id: &str,
        provider_id: Option<AiProviderId>,
        model: Option<String>,
    ) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        conv.provider_id = provider_id;
        conv.model = model
            .map(|m| sanitize_single_line(&m, MAX_AI_MODEL_CHARS))
            .filter(|m| !m.is_empty());
        true
    }

    /// Updates the persisted assistant mode (`Some(true)` = Troubleshooting Assistant,
    /// `Some(false)` = Pure Chat) for conversation `id`.
    pub fn set_conversation_assistant_mode(
        &mut self,
        id: &str,
        assistant_mode: Option<bool>,
    ) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        conv.assistant_mode = assistant_mode;
        true
    }

    /// Clears all messages inside conversation `id` while keeping the thread,
    /// its title, scope, selected provider/model, assistant mode, and monotonic
    /// `next_message_id` intact (R4).
    pub fn clear_conversation_messages(&mut self, id: &str, now_unix: u64) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        conv.next_message_id = conv.effective_next_message_id();
        conv.messages.clear();
        conv.updated_unix = conv.updated_unix.max(now_unix);
        true
    }

    /// Renames a conversation thread; an empty or whitespace-only title clears the
    /// custom title so it reverts to the first-message excerpt.
    pub fn rename_thread(&mut self, id: &str, title: impl Into<String>) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        let cleaned = sanitize_single_line(&title.into(), MAX_AI_THREAD_TITLE_CHARS);
        conv.title = (!cleaned.is_empty()).then_some(cleaned);
        true
    }

    /// Deletes a single conversation thread by id.
    pub fn delete_thread(&mut self, id: &str) -> bool {
        self.clear_conversation(id)
    }

    /// Truncates messages in conversation `id` from `index` onward (keeping
    /// messages `0..index`). Used for Edit & Resend and Regenerate.
    ///
    /// Returns `true` if the conversation existed and at least one message was removed.
    pub fn truncate_from(&mut self, id: &str, index: usize) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        if index >= conv.messages.len() {
            return false;
        }
        conv.next_message_id = conv.effective_next_message_id();
        conv.messages.truncate(index);
        true
    }

    /// Pops a trailing cancelled assistant message from conversation `id` if present.
    pub fn pop_trailing_cancelled_assistant(&mut self, id: &str) -> bool {
        let Some(conv) = self.conversations.iter_mut().find(|conv| conv.id == id) else {
            return false;
        };
        if conv
            .messages
            .last()
            .is_some_and(|msg| msg.role == AiMessageRole::Assistant && msg.cancelled)
        {
            conv.next_message_id = conv.effective_next_message_id();
            conv.messages.pop();
            true
        } else {
            false
        }
    }

    /// Appends a message to conversation `id` (creating it if needed) while
    /// enforcing per-message, per-conversation, and total conversation bounds.
    pub fn push_message(
        &mut self,
        id: impl Into<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        self.push_message_in_scope(id, None, provider_id, message);
    }

    /// Appends a message to conversation `id`, recording `scope` when creating
    /// a new multi-thread conversation.
    pub fn push_message_in_scope(
        &mut self,
        id: impl Into<String>,
        scope: Option<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        let id = id.into();
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return;
        }
        let mut message = normalize_message(message);
        let updated_unix = message.created_unix;
        let normalized_scope = scope
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != trimmed_id);

        if let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|conv| conv.id == trimmed_id)
        {
            if conv.scope.is_none() && normalized_scope.is_some() {
                conv.scope = normalized_scope;
            }
            if provider_id.is_some() {
                conv.provider_id = provider_id;
            }
            conv.ensure_backfilled_message_ids();
            let assigned_id = match message.id {
                Some(explicit) => explicit,
                None => conv.effective_next_message_id(),
            };
            message.id = Some(assigned_id);
            conv.next_message_id = conv.next_message_id.max(assigned_id.saturating_add(1));
            conv.updated_unix = conv.updated_unix.max(updated_unix);
            conv.messages.push(message);
            if conv.messages.len() > MAX_AI_MESSAGES_PER_CONVERSATION {
                let excess = conv.messages.len() - MAX_AI_MESSAGES_PER_CONVERSATION;
                conv.messages.drain(..excess);
            }
        } else {
            let new_id = trimmed_id.to_owned();
            let assigned_id = message.id.unwrap_or(0);
            message.id = Some(assigned_id);
            let conv_model = message.model.clone();
            self.conversations.push(AiConversation {
                id: new_id.clone(),
                scope: normalized_scope,
                title: None,
                provider_id,
                model: conv_model,
                assistant_mode: None,
                next_message_id: assigned_id.saturating_add(1),
                updated_unix,
                messages: vec![message],
            });
            self.evict_excess(&new_id);
        }
    }

    /// Ensures the final turn in conversation `id` is `message` without creating
    /// a duplicate user turn on Retry (R4):
    ///
    /// - If the conversation ends with an identical `User` message (e.g. previous
    ///   attempt failed before any assistant reply was recorded), refreshes that
    ///   user turn in place instead of appending a second copy.
    /// - If the conversation ends with `[User(same), Assistant { cancelled: true }]`
    ///   (previous stream was stopped mid-reply), drops the cancelled stub and
    ///   refreshes that user turn in place.
    /// - Otherwise appends `message` as a new turn (including when the user asks
    ///   the same question again after a completed assistant reply).
    pub fn ensure_last_user_turn(
        &mut self,
        id: impl Into<String>,
        scope: Option<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        let id = id.into();
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return;
        }
        let message = normalize_message(message);
        if message.role != AiMessageRole::User {
            self.push_message_in_scope(trimmed_id, scope, provider_id, message);
            return;
        }

        if let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|conv| conv.id == trimmed_id)
        {
            let matches_after_cancelled = conv.messages.len() >= 2
                && conv
                    .messages
                    .last()
                    .is_some_and(|m| m.role == AiMessageRole::Assistant && m.cancelled)
                && conv
                    .messages
                    .get(conv.messages.len() - 2)
                    .is_some_and(|m| m.role == AiMessageRole::User && m.content == message.content);
            if matches_after_cancelled {
                conv.next_message_id = conv.effective_next_message_id();
                conv.messages.pop();
            }

            if let Some(last) = conv.messages.last_mut()
                && last.role == AiMessageRole::User
                && last.content == message.content
            {
                last.created_unix = last.created_unix.max(message.created_unix);
                if !message.context_labels.is_empty() {
                    last.context_labels = message.context_labels;
                }
                if provider_id.is_some() {
                    conv.provider_id = provider_id;
                }
                conv.updated_unix = conv.updated_unix.max(last.created_unix);
                return;
            }
        }

        self.push_message_in_scope(trimmed_id, scope, provider_id, message);
    }

    fn evict_excess(&mut self, protect_id: &str) {
        while self.conversations.len() > MAX_AI_CONVERSATIONS {
            let victim = self
                .conversations
                .iter()
                .enumerate()
                .filter(|(_, conv)| conv.id != protect_id)
                .min_by_key(|(_, conv)| conv.updated_unix)
                .map(|(idx, _)| idx);
            if let Some(idx) = victim {
                self.conversations.remove(idx);
            } else {
                break;
            }
        }
    }

    /// Removes one conversation by id.
    pub fn clear_conversation(&mut self, id: &str) -> bool {
        let before = self.conversations.len();
        self.conversations.retain(|conv| conv.id != id);
        self.conversations.len() != before
    }

    /// Clears all local AI conversation history.
    pub fn clear_all(&mut self) {
        self.conversations.clear();
    }

    /// Retain the chats started while this file was unavailable. The provisional
    /// threads have independent ids. Recovery must never append their messages
    /// to an old conversation with the same scope, or evict an existing thread.
    ///
    /// # Errors
    ///
    /// Returns an error without changing either book if the combined history
    /// would exceed the storage limits or contain conflicting ids.
    pub fn append_distinct_threads(&mut self, provisional: &Self) -> Result<(), String> {
        let previous_len = self.conversations.len();
        self.conversations
            .extend_from_slice(&provisional.conversations);
        if let Err(reason) = self.validate() {
            self.conversations.truncate(previous_len);
            return Err(reason);
        }
        Ok(())
    }

    /// Validates a loaded history document.
    ///
    /// # Errors
    ///
    /// Returns a reason string if the version is wrong, conversation ids are
    /// blank or duplicated, or bounds are exceeded.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != AI_HISTORY_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported ({AI_HISTORY_FORMAT_VERSION})",
                self.version
            ));
        }
        if self.conversations.len() > MAX_AI_CONVERSATIONS {
            return Err(format!(
                "AI history has {} conversations, exceeding the {MAX_AI_CONVERSATIONS} limit",
                self.conversations.len()
            ));
        }
        let mut seen = HashSet::new();
        for conv in &self.conversations {
            if conv.id.trim().is_empty() {
                return Err("an AI conversation has an empty id".to_owned());
            }
            if !seen.insert(conv.id.as_str()) {
                return Err(format!("two AI conversations share the id \"{}\"", conv.id));
            }
            if let Some(scope) = conv.scope.as_deref()
                && scope.trim().is_empty()
            {
                return Err(format!(
                    "AI conversation \"{}\" has an empty scope",
                    conv.id
                ));
            }
            if let Some(title) = conv.title.as_deref()
                && title.chars().count() > MAX_AI_THREAD_TITLE_CHARS
            {
                return Err(format!(
                    "AI conversation \"{}\" title exceeds {MAX_AI_THREAD_TITLE_CHARS} characters",
                    conv.id
                ));
            }
            if let Some(model) = conv.model.as_deref()
                && (model.trim().is_empty()
                    || model.chars().any(char::is_control)
                    || model.chars().count() > MAX_AI_MODEL_CHARS)
            {
                return Err(format!(
                    "AI conversation \"{}\" has an unusable model identifier",
                    conv.id
                ));
            }
            if conv.messages.len() > MAX_AI_MESSAGES_PER_CONVERSATION {
                return Err(format!(
                    "AI conversation \"{}\" has {} messages, exceeding {MAX_AI_MESSAGES_PER_CONVERSATION}",
                    conv.id,
                    conv.messages.len()
                ));
            }
            let mut seen_msg_ids = HashSet::new();
            for message in &conv.messages {
                if let Some(mid) = message.id
                    && !seen_msg_ids.insert(mid)
                {
                    return Err(format!(
                        "AI conversation \"{}\" has duplicate message id {mid}",
                        conv.id
                    ));
                }
                if message.content.chars().count() > MAX_AI_MESSAGE_CHARS {
                    return Err(format!(
                        "a message in AI conversation \"{}\" exceeds {MAX_AI_MESSAGE_CHARS} characters",
                        conv.id
                    ));
                }
                if message.context_labels.len() > MAX_AI_CONTEXT_LABELS {
                    return Err(format!(
                        "a message in AI conversation \"{}\" has {} context labels, exceeding {MAX_AI_CONTEXT_LABELS}",
                        conv.id,
                        message.context_labels.len()
                    ));
                }
                for label in &message.context_labels {
                    if label.chars().count() > MAX_AI_CONTEXT_LABEL_CHARS {
                        return Err(format!(
                            "a context label in AI conversation \"{}\" exceeds {MAX_AI_CONTEXT_LABEL_CHARS} characters",
                            conv.id
                        ));
                    }
                }
                if let Some(model) = message.model.as_deref()
                    && (model.trim().is_empty()
                        || model.chars().any(char::is_control)
                        || model.chars().count() > MAX_AI_MODEL_CHARS)
                {
                    return Err(format!(
                        "a message in AI conversation \"{}\" has an unusable model identifier",
                        conv.id
                    ));
                }
                if let Some(reason) = message.finish_reason.as_deref()
                    && (reason.chars().any(char::is_control)
                        || reason.chars().count() > MAX_AI_FINISH_REASON_CHARS)
                {
                    return Err(format!(
                        "a message in AI conversation \"{}\" has an unusable finish_reason",
                        conv.id
                    ));
                }
                if message.tool_records.len() > MAX_AI_TOOL_RECORDS {
                    return Err(format!(
                        "a message in AI conversation \"{}\" has {} tool records, exceeding {MAX_AI_TOOL_RECORDS}",
                        conv.id,
                        message.tool_records.len()
                    ));
                }
                for record in &message.tool_records {
                    if record.tool_name.trim().is_empty()
                        || record.tool_name.chars().any(char::is_control)
                        || record.tool_name.chars().count() > MAX_AI_TOOL_LABEL_CHARS
                    {
                        return Err(format!(
                            "a tool record in AI conversation \"{}\" has an unusable tool_name",
                            conv.id
                        ));
                    }
                    if record.status.trim().is_empty()
                        || record.status.chars().any(char::is_control)
                        || record.status.chars().count() > MAX_AI_TOOL_STATUS_CHARS
                    {
                        return Err(format!(
                            "a tool record in AI conversation \"{}\" has an unusable status",
                            conv.id
                        ));
                    }
                    if let Some(target) = record.target.as_deref()
                        && (target.chars().any(char::is_control)
                            || target.chars().count() > MAX_AI_TOOL_LABEL_CHARS)
                    {
                        return Err(format!(
                            "a tool record in AI conversation \"{}\" has an unusable target",
                            conv.id
                        ));
                    }
                    if let Some(summary) = record.input_summary.as_deref()
                        && summary.chars().count() > MAX_AI_TOOL_SUMMARY_CHARS
                    {
                        return Err(format!(
                            "a tool record in AI conversation \"{}\" exceeds input_summary limit",
                            conv.id
                        ));
                    }
                    if let Some(summary) = record.result_summary.as_deref()
                        && summary.chars().count() > MAX_AI_TOOL_SUMMARY_CHARS
                    {
                        return Err(format!(
                            "a tool record in AI conversation \"{}\" exceeds result_summary limit",
                            conv.id
                        ));
                    }
                }
                if let Some(plan) = message.plan.as_ref() {
                    if let Some(title) = plan.title.as_deref()
                        && (title.chars().any(char::is_control)
                            || title.chars().count() > MAX_AI_PLAN_TITLE_CHARS)
                    {
                        return Err(format!(
                            "an execution plan in AI conversation \"{}\" has an unusable title",
                            conv.id
                        ));
                    }
                    if plan.steps.len() > MAX_AI_PLAN_STEPS {
                        return Err(format!(
                            "an execution plan in AI conversation \"{}\" has {} steps, exceeding {MAX_AI_PLAN_STEPS}",
                            conv.id,
                            plan.steps.len()
                        ));
                    }
                    for step in &plan.steps {
                        if let Some(call_id) = step.call_id.as_deref()
                            && (call_id.chars().any(char::is_control)
                                || call_id.chars().count() > MAX_AI_TOOL_LABEL_CHARS)
                        {
                            return Err(format!(
                                "an execution plan step in AI conversation \"{}\" has an unusable call_id",
                                conv.id
                            ));
                        }
                        if step.tool_name.trim().is_empty()
                            || step.tool_name.chars().any(char::is_control)
                            || step.tool_name.chars().count() > MAX_AI_TOOL_LABEL_CHARS
                        {
                            return Err(format!(
                                "an execution plan step in AI conversation \"{}\" has an unusable tool_name",
                                conv.id
                            ));
                        }
                        if step.title.trim().is_empty()
                            || step.title.chars().any(char::is_control)
                            || step.title.chars().count() > MAX_AI_PLAN_TITLE_CHARS
                        {
                            return Err(format!(
                                "an execution plan step in AI conversation \"{}\" has an unusable title",
                                conv.id
                            ));
                        }
                        if let Some(summary) = step.summary.as_deref()
                            && summary.chars().count() > MAX_AI_PLAN_SUMMARY_CHARS
                        {
                            return Err(format!(
                                "an execution plan step in AI conversation \"{}\" exceeds summary limit",
                                conv.id
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Device-local store for `ai_history.json`.
#[derive(Clone, Debug)]
pub struct AiHistoryStore {
    root: PathBuf,
}

impl AiHistoryStore {
    /// A store inside `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `ai_history.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the device-local AI history strictly.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, secret-key, or
    /// validation failure.
    pub fn load(&self) -> Result<AiHistoryBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            AI_HISTORY_FORMAT_VERSION,
            LABEL,
            AiHistoryBook::validate,
        )
    }

    /// Writes the device-local AI history atomically with `0o600` permissions.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on validation, encode, or write failure.
    pub fn save(&self, book: &AiHistoryBook) -> Result<(), PersistError> {
        book.validate().map_err(|reason| PersistError::Encode {
            label: LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }

    /// Clears all stored local AI history by saving an empty book.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] if writing fails.
    pub fn clear(&self) -> Result<(), PersistError> {
        self.save(&AiHistoryBook::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shellune-ai-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn recovered_threads_remain_separate_and_a_conflict_never_removes_saved_history() {
        let mut saved = AiHistoryBook::new();
        saved.push_message("global", None, AiHistoryMessage::user("old", 1));
        let mut temporary = AiHistoryBook::new();
        let id = temporary.create_thread("global", 2);
        temporary.push_message(&id, None, AiHistoryMessage::user("new", 2));
        saved.append_distinct_threads(&temporary).unwrap();
        assert_eq!(saved.threads_for_scope("global").len(), 2);
        assert_eq!(saved.get("global").unwrap().messages[0].content, "old");
        assert_eq!(saved.get(&id), temporary.get(&id));
        let before = saved.clone();
        assert!(saved.append_distinct_threads(&temporary).is_err());
        assert_eq!(saved.conversations(), before.conversations());

        while saved.conversations().len() < MAX_AI_CONVERSATIONS {
            saved.create_thread("global", 3);
        }
        let mut more = AiHistoryBook::new();
        more.create_thread("global", 4);
        let before = saved.clone();
        assert!(saved.append_distinct_threads(&more).is_err());
        assert_eq!(saved.conversations(), before.conversations());
    }

    #[test]
    fn history_round_trips_clears_and_rejects_secret_keys() {
        let dir = scratch("round-trip");
        let store = AiHistoryStore::at(&dir);
        assert!(store.load().expect("missing is empty").is_empty());

        let provider = AiProviderId::new();
        let mut book = AiHistoryBook::new();
        book.push_message(
            "global",
            Some(provider),
            AiHistoryMessage::user("Why is nginx returning 502?", 100)
                .with_context_labels(["Host: prod-web", "Selection"]),
        );
        book.push_message(
            "global",
            Some(provider),
            AiHistoryMessage::assistant("Check upstream socket", 101, true),
        );
        store.save(&book).expect("saves");
        assert_eq!(store.load().expect("loads"), book);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        store.clear().expect("clears");
        assert!(store.load().expect("empty after clear").is_empty());

        // Secret key injected is refused.
        std::fs::write(
            store.path(),
            br#"{"version":1,"conversations":[],"token":"leaked"}"#,
        )
        .expect("write");
        let err = store.load().expect_err("secret key rejected").to_string();
        assert!(err.contains("token"), "{err}");
        assert!(!err.contains("leaked"), "{err}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_v0_4_56_legacy_history_without_scope_title_or_context_labels() {
        let dir = scratch("legacy-v0456");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = AiHistoryStore::at(&dir);
        let legacy = br#"{
            "version": 1,
            "conversations": [
                {
                    "id": "host:abc",
                    "updated_unix": 500,
                    "messages": [
                        { "role": "user", "content": "Check nginx error log\nline 2", "created_unix": 500 }
                    ]
                }
            ]
        }"#;
        std::fs::write(store.path(), legacy).expect("write");
        let book = store.load().expect("loads legacy");
        let conv = book.get("host:abc").expect("conv");
        assert_eq!(conv.scope, None);
        assert_eq!(conv.title, None);
        assert_eq!(conv.effective_scope(), "host:abc");
        assert_eq!(
            conv.display_title().as_deref(),
            Some("Check nginx error log")
        );
        assert!(conv.messages[0].context_labels.is_empty());
        assert_eq!(book.threads_for_scope("host:abc").len(), 1);

        // Re-serializing preserves omission of absent optional fields.
        let json = serde_json::to_string(&book).expect("encodes");
        assert!(!json.contains("context_labels"), "{json}");
        assert!(!json.contains("\"scope\""), "{json}");
        assert!(!json.contains("\"title\""), "{json}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn multi_thread_lifecycle_truncation_and_retry_without_duplicating() {
        let mut book = AiHistoryBook::new();
        let scope = "host:prod-1";
        let t1 = book.create_thread(scope, 100);
        let t2 = book.create_thread(scope, 200);
        let other = book.create_thread("global", 300);

        assert!(t1.starts_with("thread:"));
        assert_ne!(t1, t2);
        assert_eq!(
            book.threads_for_scope(scope)
                .into_iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![t2.as_str(), t1.as_str()]
        );
        assert_eq!(book.threads_for_scope("global").len(), 1);
        assert!(book.get(&t1).expect("t1").display_title().is_none());

        // Rename and clear custom title.
        assert!(book.rename_thread(&t1, "  Disk triage\nnotes "));
        assert_eq!(
            book.get(&t1).expect("t1").display_title().as_deref(),
            Some("Disk triage notes")
        );
        assert!(book.rename_thread(&t1, "   "));
        assert!(book.get(&t1).expect("t1").title.is_none());

        // Retry after error (last turn is identical User) must NOT duplicate.
        book.ensure_last_user_turn(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::user("df -h?", 110).with_context_labels(["Host"]),
        );
        book.ensure_last_user_turn(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::user("df -h?", 115).with_context_labels(["Host", "Note"]),
        );
        assert_eq!(book.get(&t1).expect("t1").messages.len(), 1);
        assert_eq!(book.get(&t1).expect("t1").messages[0].created_unix, 115);
        assert_eq!(
            book.get(&t1).expect("t1").messages[0].context_labels,
            vec!["Host", "Note"]
        );

        // Retry after cancelled assistant stream drops the cancelled stub and reuses the User turn.
        book.push_message_in_scope(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::assistant("partial...", 116, true),
        );
        assert_eq!(book.get(&t1).expect("t1").messages.len(), 2);
        book.ensure_last_user_turn(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::user("df -h?", 120),
        );
        assert_eq!(book.get(&t1).expect("t1").messages.len(), 1);
        assert_eq!(
            book.get(&t1).expect("t1").messages[0].role,
            AiMessageRole::User
        );

        // After a completed assistant reply, asking the same question again appends a new turn.
        book.push_message_in_scope(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::assistant("Disk is 70% full.", 121, false),
        );
        book.ensure_last_user_turn(
            &t1,
            Some(scope.to_owned()),
            None,
            AiHistoryMessage::user("df -h?", 130),
        );
        assert_eq!(book.get(&t1).expect("t1").messages.len(), 3);

        // Truncate for Regenerate / Edit & Resend.
        assert!(book.truncate_from(&t1, 1));
        assert_eq!(book.get(&t1).expect("t1").messages.len(), 1);
        assert!(!book.truncate_from(&t1, 1));

        // Delete thread leaves sibling threads intact.
        assert!(book.delete_thread(&t2));
        assert!(book.get(&t2).is_none());
        assert_eq!(book.threads_for_scope(scope).len(), 1);
        assert!(book.get(&other).is_some());
    }

    #[test]
    fn enforces_200_conversation_cap_by_evicting_oldest_updated() {
        let mut book = AiHistoryBook::new();
        let mut first_id = String::new();
        for i in 0..=MAX_AI_CONVERSATIONS {
            let id = book.create_thread("global", 1000 + i as u64);
            if i == 0 {
                first_id = id;
            }
        }
        assert_eq!(book.conversations().len(), MAX_AI_CONVERSATIONS);
        assert!(
            book.get(&first_id).is_none(),
            "oldest thread should be evicted once cap is exceeded"
        );
        assert_eq!(book.validate(), Ok(()));
    }

    #[test]
    fn conversation_model_assistant_mode_stable_ids_usage_tools_and_clear_messages_work() {
        let dir = scratch("enhanced-history");
        let store = AiHistoryStore::at(&dir);
        let provider = AiProviderId::new();
        let mut book = AiHistoryBook::new();
        let tid = book.create_thread("host:prod-1", 100);
        assert!(book.rename_thread(&tid, "502 Triage"));
        assert!(book.set_conversation_model(&tid, Some(provider), Some("gpt-4.1-mini".to_owned())));
        assert!(book.set_conversation_assistant_mode(&tid, Some(true)));

        // Push >200 messages and verify stable monotonic IDs survive drain(..excess).
        for idx in 0..205u64 {
            book.push_message_in_scope(
                &tid,
                Some("host:prod-1".to_owned()),
                Some(provider),
                if idx % 2 == 0 {
                    AiHistoryMessage::user(format!("Q{idx}"), 200 + idx)
                } else {
                    AiHistoryMessage::assistant(format!("A{idx}"), 200 + idx, false)
                        .with_model("gpt-4.1-mini")
                        .with_finish_reason("stop")
                        .with_usage(AiStoredUsage {
                            input_units: 120,
                            output_units: 45,
                            total_units: 165,
                        })
                        .with_tool_records(vec![AiStoredToolRecord {
                            tool_name: "read_terminal_output".to_owned(),
                            target: Some("prod-1".to_owned()),
                            status: "ok".to_owned(),
                            input_summary: Some("lines=50".to_owned()),
                            result_summary: Some("nginx ok <redacted>".to_owned()),
                            redacted: true,
                            duration_ms: Some(12),
                        }])
                },
            );
        }

        let conv = book.get(&tid).expect("thread exists");
        assert_eq!(conv.messages.len(), MAX_AI_MESSAGES_PER_CONVERSATION);
        assert_eq!(conv.next_message_id, 205);
        assert_eq!(conv.messages.first().and_then(|m| m.id), Some(5));
        assert_eq!(conv.messages.last().and_then(|m| m.id), Some(204));
        assert_eq!(conv.model.as_deref(), Some("gpt-4.1-mini"));
        assert_eq!(conv.assistant_mode, Some(true));

        let last_assistant = conv
            .messages
            .iter()
            .rev()
            .find(|m| m.role == AiMessageRole::Assistant)
            .expect("assistant message");
        assert_eq!(last_assistant.model.as_deref(), Some("gpt-4.1-mini"));
        assert_eq!(last_assistant.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            last_assistant.usage,
            Some(AiStoredUsage {
                input_units: 120,
                output_units: 45,
                total_units: 165,
            })
        );
        assert_eq!(last_assistant.tool_records.len(), 1);
        assert!(last_assistant.tool_records[0].redacted);

        // Persisted JSON passes strict SECRET_KEYS load check and round-trips losslessly.
        store.save(&book).expect("saves");
        let loaded = store.load().expect("loads");
        assert_eq!(loaded, book);

        // clear_conversation_messages clears messages WITHOUT deleting the thread or its metadata.
        assert!(book.clear_conversation_messages(&tid, 999));
        let cleared = book
            .get(&tid)
            .expect("thread preserved after clear_conversation_messages");
        assert!(cleared.messages.is_empty());
        assert_eq!(cleared.title.as_deref(), Some("502 Triage"));
        assert_eq!(cleared.provider_id, Some(provider));
        assert_eq!(cleared.model.as_deref(), Some("gpt-4.1-mini"));
        assert_eq!(cleared.assistant_mode, Some(true));
        assert_eq!(cleared.next_message_id, 205);
        assert_eq!(cleared.updated_unix, 999);

        // Next message pushed after clearing continues monotonic IDs (205, not 0).
        book.push_message_in_scope(
            &tid,
            Some("host:prod-1".to_owned()),
            Some(provider),
            AiHistoryMessage::user("Fresh turn", 1000),
        );
        assert_eq!(book.get(&tid).expect("exists").messages[0].id, Some(205));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_v062_truncate_and_pop_cancelled_preserve_monotonic_message_ids() {
        // Simulate a legacy v0.6.2 ai_history.json (next_message_id == 0, messages have id: None).
        let legacy_json = r#"{
            "version": 1,
            "conversations": [
                {
                    "id": "conv-truncate",
                    "updated_unix": 100,
                    "messages": [
                        {"role": "user", "content": "q0", "created_unix": 10},
                        {"role": "assistant", "content": "a1", "created_unix": 20},
                        {"role": "user", "content": "q2", "created_unix": 30}
                    ]
                },
                {
                    "id": "conv-pop",
                    "updated_unix": 100,
                    "messages": [
                        {"role": "user", "content": "q0", "created_unix": 10},
                        {"role": "assistant", "content": "partial", "created_unix": 20, "cancelled": true}
                    ]
                },
                {
                    "id": "conv-retry",
                    "updated_unix": 100,
                    "messages": [
                        {"role": "user", "content": "q0", "created_unix": 10},
                        {"role": "assistant", "content": "partial", "created_unix": 20, "cancelled": true}
                    ]
                }
            ]
        }"#;
        let mut book: AiHistoryBook = serde_json::from_str(legacy_json).expect("legacy parses");
        assert_eq!(book.get("conv-truncate").expect("c1").next_message_id, 0);
        assert_eq!(
            book.get("conv-truncate").expect("c1").message_id_at(1),
            Some(1)
        );
        assert_eq!(
            book.get("conv-truncate").expect("c1").message_id_at(2),
            Some(2)
        );

        // Truncating from index 1 must advance next_message_id to 3 before removing fallback IDs 1 & 2.
        assert!(book.truncate_from("conv-truncate", 1));
        assert_eq!(book.get("conv-truncate").expect("c1").next_message_id, 3);
        book.push_message(
            "conv-truncate",
            None,
            AiHistoryMessage::assistant("regenerated", 40, false),
        );
        let c1 = book.get("conv-truncate").expect("c1");
        assert_eq!(c1.messages.len(), 2);
        assert_eq!(c1.messages[0].id, Some(0));
        assert_eq!(
            c1.messages[1].id,
            Some(3),
            "must never reuse removed fallback id 1 or 2"
        );

        // Popping trailing cancelled assistant on legacy conversation must advance next_message_id to 2.
        assert!(book.pop_trailing_cancelled_assistant("conv-pop"));
        assert_eq!(book.get("conv-pop").expect("c2").next_message_id, 2);
        book.push_message(
            "conv-pop",
            None,
            AiHistoryMessage::assistant("fresh reply", 50, false),
        );
        let c2 = book.get("conv-pop").expect("c2");
        assert_eq!(c2.messages.len(), 2);
        assert_eq!(c2.messages[0].id, Some(0));
        assert_eq!(
            c2.messages[1].id,
            Some(2),
            "must never reuse popped cancelled assistant fallback id 1"
        );

        // Retry via ensure_last_user_turn after legacy cancelled assistant also advances next_message_id to 2.
        book.ensure_last_user_turn("conv-retry", None, None, AiHistoryMessage::user("q0", 60));
        assert_eq!(book.get("conv-retry").expect("c3").next_message_id, 2);
        book.push_message(
            "conv-retry",
            None,
            AiHistoryMessage::assistant("retried reply", 61, false),
        );
        let c3 = book.get("conv-retry").expect("c3");
        assert_eq!(c3.messages[1].id, Some(2));
    }

    #[test]
    fn execution_plan_persists_with_backward_compatibility_for_existing_history() {
        let dir = scratch("execution-plan");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = AiHistoryStore::at(&dir);

        // Existing ai_history.json without `plan` loads cleanly and stays unchanged on re-encode.
        let legacy = r#"{
  "version": 1,
  "conversations": [
    {
      "id": "global",
      "updated_unix": 100,
      "messages": [
        {
          "role": "user",
          "content": "check nginx",
          "created_unix": 99
        },
        {
          "role": "assistant",
          "content": "nginx is healthy",
          "created_unix": 100
        }
      ]
    }
  ]
}"#;
        std::fs::write(store.path(), legacy).expect("write legacy");
        let mut book = store.load().expect("legacy loads");
        assert_eq!(book.get("global").expect("conv").messages[1].plan, None);
        let legacy_json = serde_json::to_string(&book).expect("encodes");
        assert!(!legacy_json.contains("\"plan\""), "{legacy_json}");

        // Messages with structured execution plans round-trip cleanly.
        let plan = AiExecutionPlan {
            title: Some("Diagnose high CPU".to_owned()),
            steps: vec![
                AiPlanStep {
                    call_id: Some("call_1".to_owned()),
                    tool_name: "read_monitor_metrics".to_owned(),
                    title: "Inspect CPU and memory snapshot".to_owned(),
                    status: AiPlanStepStatus::Completed,
                    summary: Some("CPU 94%, Mem 68%".to_owned()),
                },
                AiPlanStep {
                    call_id: Some("call_2".to_owned()),
                    tool_name: "list_monitor_processes".to_owned(),
                    title: "List top CPU processes".to_owned(),
                    status: AiPlanStepStatus::Completed,
                    summary: Some("java (pid 1421) at 89%".to_owned()),
                },
                AiPlanStep {
                    call_id: Some("call_3".to_owned()),
                    tool_name: "execute_terminal_command".to_owned(),
                    title: "Capture thread dump".to_owned(),
                    status: AiPlanStepStatus::Skipped,
                    summary: Some("Cancelled by user".to_owned()),
                },
            ],
            cancelled_remaining: true,
        };
        book.push_message(
            "global",
            None,
            AiHistoryMessage::assistant("Done inspecting CPU.", 200, false).with_plan(plan.clone()),
        );
        store.save(&book).expect("saves with plan");
        let loaded = store.load().expect("reloads with plan");
        let saved_plan = loaded
            .get("global")
            .expect("conv")
            .messages
            .last()
            .expect("last msg")
            .plan
            .as_ref()
            .expect("plan persisted");
        assert_eq!(saved_plan, &plan);
        assert!(saved_plan.cancelled_remaining);
        assert_eq!(saved_plan.steps[2].status, AiPlanStepStatus::Skipped);

        let _ = std::fs::remove_dir_all(dir);
    }
}
