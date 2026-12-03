//! Device-local AI conversation history (`ai_history.json`, R5, R11).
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

/// Maximum number of retained conversations per machine.
pub const MAX_AI_CONVERSATIONS: usize = 50;

/// Maximum number of messages kept per conversation.
pub const MAX_AI_MESSAGES_PER_CONVERSATION: usize = 200;

/// Maximum characters per stored message.
pub const MAX_AI_MESSAGE_CHARS: usize = 64_000;

const LABEL: &str = "AI conversation history";

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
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
}

/// One session- or workspace-scoped local AI conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConversation {
    /// Stable conversation scope key (e.g. `"global"` or `"host:<uuid>"` / `"session:<uuid>"`).
    pub id: String,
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

    /// Looks up one conversation by its scope key.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AiConversation> {
        self.conversations.iter().find(|conv| conv.id == id)
    }

    /// Appends a message to conversation `id` (creating it if needed) while
    /// enforcing per-message, per-conversation, and total conversation bounds.
    pub fn push_message(
        &mut self,
        id: impl Into<String>,
        provider_id: Option<AiProviderId>,
        mut message: AiHistoryMessage,
    ) {
        let id = id.into();
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return;
        }
        if message.content.chars().count() > MAX_AI_MESSAGE_CHARS {
            message.content = message.content.chars().take(MAX_AI_MESSAGE_CHARS).collect();
        }
        let updated_unix = message.created_unix;
        if let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|conv| conv.id == trimmed_id)
        {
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
            self.conversations.push(AiConversation {
                id: trimmed_id.to_owned(),
                provider_id,
                updated_unix,
                messages: vec![message],
            });
            if self.conversations.len() > MAX_AI_CONVERSATIONS {
                // Evict the oldest-updated conversation.
                if let Some((oldest_idx, _)) = self
                    .conversations
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, conv)| conv.updated_unix)
                {
                    self.conversations.remove(oldest_idx);
                }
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
            AiHistoryMessage {
                role: AiMessageRole::User,
                content: "Why is nginx returning 502?".to_owned(),
                created_unix: 100,
                cancelled: false,
            },
        );
        book.push_message(
            "global",
            Some(provider),
            AiHistoryMessage {
                role: AiMessageRole::Assistant,
                content: "Check upstream socket".to_owned(),
                created_unix: 101,
                cancelled: true,
            },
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
}
