//! Device-local AI conversation history (`ai_history.json`, R4, R5, R9, R11).
//!
//! Conversation transcripts stay strictly on this machine and are deliberately
//! excluded from `DATA_FILES`, [`crate::LocalState`], [`crate::SharedData`],
//! portable backups, and WebDAV sync.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::AiProviderId;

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

const AUTO_TITLE_MAX_CHARS: usize = 60;

const LABEL: &str = "AI conversation history";

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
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

/// One persisted message inside a local AI conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHistoryMessage {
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
}

impl AiHistoryMessage {
    /// Creates a user turn with no attached context labels.
    #[must_use]
    pub fn user(content: impl Into<String>, created_unix: u64) -> Self {
        Self {
            role: AiMessageRole::User,
            content: content.into(),
            created_unix,
            cancelled: false,
            context_labels: Vec::new(),
        }
    }

    /// Creates an assistant turn.
    #[must_use]
    pub fn assistant(content: impl Into<String>, created_unix: u64, cancelled: bool) -> Self {
        Self {
            role: AiMessageRole::Assistant,
            content: content.into(),
            created_unix,
            cancelled,
            context_labels: Vec::new(),
        }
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
            updated_unix: now_unix,
            messages: Vec::new(),
        });
        self.evict_excess(&id);
        id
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
        let message = normalize_message(message);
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
            conv.updated_unix = conv.updated_unix.max(updated_unix);
            conv.messages.push(message);
            if conv.messages.len() > MAX_AI_MESSAGES_PER_CONVERSATION {
                let excess = conv.messages.len() - MAX_AI_MESSAGES_PER_CONVERSATION;
                conv.messages.drain(..excess);
            }
        } else {
            let new_id = trimmed_id.to_owned();
            self.conversations.push(AiConversation {
                id: new_id.clone(),
                scope: normalized_scope,
                title: None,
                provider_id,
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
            if conv.messages.len() > MAX_AI_MESSAGES_PER_CONVERSATION {
                return Err(format!(
                    "AI conversation \"{}\" has {} messages, exceeding {MAX_AI_MESSAGES_PER_CONVERSATION}",
                    conv.id,
                    conv.messages.len()
                ));
            }
            for message in &conv.messages {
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
}
