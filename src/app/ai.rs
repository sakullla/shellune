//! Built-in AI Assistant state: provider library, device-local conversation
//! history, explicit context chips, per-conversation isolated drafts, concurrent
//! streaming + approval-gated internal/external tool loop, multi-step execution
//! plans, multi-file Diff review, and provider editor state (R1–R7, R10, R11).
//!
//! Deliberately contains zero ACP (Agent Client Protocol) state or configuration (R11).

mod context;
mod model_catalog;
use context::ActiveContext;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui::{Entity, FocusHandle, Pixels, ScrollHandle, px};
use uuid::Uuid;

use shellune_ai::{
    AiTokenUsage, AiToolCall, ChatMessage, ContextChip, ExplicitContext, FinishReason,
    assemble_user_prompt,
};
use shellune_core::{
    AiBookProblem, AiProtocol, AiProviderBook, AiProviderConfig, AiProviderId, AiProviderProblem,
    AiReasoningEffort, ExternalMcpServerId, HostId, MdBlock, SecretString, SessionId,
    check_ai_output_limit, parse_markdown,
};
use shellune_mcp::{
    ApprovalContext, ApprovalOperation, ApprovalRiskAssessment, ApprovalRiskLevel,
    ExecuteCommandOptions, SftpWriteDiff, SftpWritePreview,
};
use shellune_storage::{
    AiConversation, AiExecutionPlan, AiHistoryBook, AiHistoryMessage, AiHistoryStore,
    AiMessageRole, AiPlanStep, AiPlanStepStatus, AiProviderStore, AiStoredToolRecord,
};

use crate::app::copy::{self, Locale};
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;

/// Maximum number of sequential tool-call steps permitted within a single user
/// turn in Troubleshooting Assistant mode (prevents unbounded loops, R3).
pub const AI_MAX_TOOL_STEPS: usize = 12;

/// Why an AI provider configuration, rule, or slash template save was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiProviderSaveError {
    /// Core provider field validation failed.
    Problem(AiProviderProblem),
    /// Extended provider options, system rules, or slash template validation failed.
    Book(AiBookProblem),
    /// Atomic persistence failed or an unreadable file was protected from overwrite.
    Write(String),
}

impl AiProviderSaveError {
    /// Localized explanation for Settings inline errors and toasts.
    #[must_use]
    pub fn text(&self, locale: Locale) -> String {
        match self {
            Self::Problem(problem) => copy::ai_provider_problem_text(problem, locale),
            Self::Book(problem) => copy::ai_book_problem_text(problem, locale),
            Self::Write(reason) => {
                let strings = copy::ai_for(locale);
                copy::fill(strings.save_failed, &[("reason", reason)])
            }
        }
    }
}

/// Syncable non-secret AI provider configurations, rules, and custom slash templates (`ai_providers.json`).
#[derive(Clone, Debug)]
pub struct AiProviderLibrary {
    store: AiProviderStore,
    book: AiProviderBook,
    read_problem: Option<String>,
    write_problem: Option<String>,
    hold: bool,
    held: bool,
}

impl AiProviderLibrary {
    /// Reads `ai_providers.json` strictly from `store`.
    #[must_use]
    pub fn load(store: AiProviderStore) -> Self {
        match store.load() {
            Ok(book) => Self {
                store,
                book,
                read_problem: None,
                write_problem: None,
                hold: false,
                held: false,
            },
            Err(error) => Self {
                read_problem: Some(error.to_string()),
                store,
                book: AiProviderBook::new(),
                write_problem: None,
                hold: false,
                held: false,
            },
        }
    }

    /// Current in-memory provider book.
    #[must_use]
    pub fn book(&self) -> &AiProviderBook {
        &self.book
    }

    /// Holds writes while backup import / WebDAV sync owns the data files.
    pub fn hold_writes(&mut self) {
        self.hold = true;
    }

    /// Whether a change is being held back and is not on disk yet.
    #[must_use]
    pub fn has_held_writes(&self) -> bool {
        self.hold && self.held
    }

    /// Releases held writes and reports whether providers changed meanwhile.
    pub fn release_writes(&mut self) -> bool {
        self.hold = false;
        std::mem::take(&mut self.held)
    }

    /// All configured providers.
    #[must_use]
    pub fn providers(&self) -> &[AiProviderConfig] {
        self.book.providers()
    }

    /// Looks up one provider by id.
    #[must_use]
    pub fn get(&self, id: AiProviderId) -> Option<&AiProviderConfig> {
        self.book.get(id)
    }

    /// Default provider id, if set.
    #[must_use]
    pub fn default_provider_id(&self) -> Option<AiProviderId> {
        self.book.default_provider_id()
    }

    /// Active default provider (falling back to the first configured provider).
    #[must_use]
    pub fn default_provider(&self) -> Option<&AiProviderConfig> {
        self.book.default_provider()
    }

    /// Whether writes are allowed.
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.read_problem.is_none()
    }

    /// Load error message, if `ai_providers.json` was corrupt or newer.
    #[must_use]
    pub fn read_problem(&self) -> Option<&str> {
        self.read_problem.as_deref()
    }

    /// Most recent save error, if any.
    #[must_use]
    pub fn write_problem(&self) -> Option<&str> {
        self.write_problem.as_deref()
    }

    /// Reads `ai_providers.json` again after it could not be read. Only an unreadable
    /// file is read again: nothing was written over it meanwhile, so the empty book kept
    /// in its place holds nothing to lose. Returns whether the file is readable now.
    pub fn reload_after_read_problem(&mut self) -> bool {
        if self.read_problem.is_none() {
            return true;
        }
        match self.store.load() {
            Ok(book) => {
                self.book = book;
                self.read_problem = None;
                self.write_problem = None;
                true
            }
            Err(error) => {
                self.read_problem = Some(error.to_string());
                false
            }
        }
    }

    /// Sets the default provider id and commits atomically.
    pub fn set_default(&mut self, id: Option<AiProviderId>) -> Result<(), AiProviderSaveError> {
        let mut next = self.book.clone();
        next.set_default(id).map_err(AiProviderSaveError::Problem)?;
        self.commit(next)
    }

    /// Commits a pre-validated provider book atomically (used after a Vault API key write succeeds).
    pub fn commit_book(&mut self, next: AiProviderBook) -> Result<(), AiProviderSaveError> {
        self.commit(next)
    }

    /// Removes one provider and commits atomically.
    pub fn remove(
        &mut self,
        id: AiProviderId,
    ) -> Result<Option<AiProviderConfig>, AiProviderSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove(id);
        if removed.is_some() {
            self.commit(next)?;
        }
        Ok(removed)
    }

    /// Updates or clears the global operational system prompt and commits atomically (R2).
    pub fn set_global_system_prompt(
        &mut self,
        prompt: Option<String>,
    ) -> Result<(), AiProviderSaveError> {
        let mut next = self.book.clone();
        next.set_global_system_prompt(prompt)
            .map_err(AiProviderSaveError::Book)?;
        self.commit(next)
    }

    /// Sets or updates a host-specific operational system rule and commits atomically (R2).
    pub fn set_host_system_prompt(
        &mut self,
        host_id: HostId,
        prompt: impl Into<String>,
    ) -> Result<(), AiProviderSaveError> {
        let mut next = self.book.clone();
        next.set_host_system_prompt(host_id, prompt)
            .map_err(AiProviderSaveError::Book)?;
        self.commit(next)
    }

    /// Removes a host-specific system rule and commits atomically (R2).
    pub fn remove_host_system_prompt(
        &mut self,
        host_id: HostId,
    ) -> Result<bool, AiProviderSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove_host_system_prompt(host_id).is_some();
        if removed {
            self.commit(next)?;
        }
        Ok(removed)
    }

    /// Creates a new custom slash command template and commits atomically (R2).
    pub fn create_slash_template(
        &mut self,
        command: impl Into<String>,
        title: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Result<String, AiProviderSaveError> {
        let mut next = self.book.clone();
        let id = next
            .create_slash_template(command, title, prompt)
            .map_err(AiProviderSaveError::Book)?;
        self.commit(next)?;
        Ok(id)
    }

    /// Updates an existing custom slash command template and commits atomically (R2).
    pub fn update_slash_template(
        &mut self,
        id: &str,
        command: impl Into<String>,
        title: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Result<(), AiProviderSaveError> {
        let mut next = self.book.clone();
        next.update_slash_template(id, command, title, prompt)
            .map_err(AiProviderSaveError::Book)?;
        self.commit(next)
    }

    /// Removes a custom slash command template and commits atomically (R2).
    pub fn remove_slash_template(&mut self, id: &str) -> Result<bool, AiProviderSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove_slash_template(id).is_some();
        if removed {
            self.commit(next)?;
        }
        Ok(removed)
    }

    fn commit(&mut self, next: AiProviderBook) -> Result<(), AiProviderSaveError> {
        if let Some(problem) = self.read_problem.clone() {
            let reason = format!("{} · {}", self.store.path().display(), problem.trim());
            self.write_problem = Some(reason.clone());
            return Err(AiProviderSaveError::Write(reason));
        }
        if self.hold {
            self.book = next;
            self.held = true;
            self.write_problem = None;
            return Ok(());
        }
        match self.store.save(&next) {
            Ok(()) => {
                self.book = next;
                self.write_problem = None;
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                self.write_problem = Some(reason.clone());
                Err(AiProviderSaveError::Write(reason))
            }
        }
    }
}

/// Device-local AI conversation history (`ai_history.json`, excluded from sync — R4, R11).
#[derive(Clone, Debug)]
pub struct AiHistoryLibrary {
    store: AiHistoryStore,
    book: AiHistoryBook,
    /// Prefix for provisional thread ids when a legacy scope id might already be on disk.
    provisional: Option<String>,
    read_problem: Option<String>,
    write_problem: Option<String>,
    /// Changes only when the visible history changes. The sidebar can reuse
    /// matches while a model streams without scanning every saved reply.
    revision: u64,
}

impl AiHistoryLibrary {
    /// Loads `ai_history.json` strictly without overwriting unreadable files.
    #[must_use]
    pub fn load(store: AiHistoryStore) -> Self {
        match store.load() {
            Ok(book) => Self {
                store,
                book,
                provisional: None,
                read_problem: None,
                write_problem: None,
                revision: 0,
            },
            Err(error) => Self {
                read_problem: Some(error.to_string()),
                store,
                book: AiHistoryBook::new(),
                provisional: Some(new_draft_thread_id()),
                write_problem: None,
                revision: 0,
            },
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Reuse the legacy scope key only after successfully reading its history.
    pub(crate) fn initial_thread(&self, scope: String) -> String {
        match &self.provisional {
            Some(prefix) => format!("{prefix}:{scope}"),
            None => scope,
        }
    }

    /// All visible conversations across every scope (R4).
    #[must_use]
    pub fn conversations(&self) -> &[AiConversation] {
        self.book.conversations()
    }

    /// Looks up one conversation by key (`"global"`, `"host:<uuid>"`, `"thread:<uuid>"`, etc.).
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AiConversation> {
        self.book.get(id)
    }

    /// Lists all conversation threads belonging to `scope`, newest-updated first (R4).
    #[must_use]
    pub fn threads_for_scope(&self, scope: &str) -> Vec<&AiConversation> {
        self.book.threads_for_scope(scope)
    }

    /// Creates a new empty conversation thread in `scope` and persists locally.
    #[allow(dead_code)]
    pub fn create_thread(&mut self, scope: impl Into<String>, now_unix: u64) -> String {
        let mut next = self.book.clone();
        let id = next.create_thread(scope, now_unix);
        self.commit(next);
        id
    }

    /// Updates persisted `(provider_id, model)` binding for conversation `id` (R2).
    pub fn set_conversation_model(
        &mut self,
        id: &str,
        provider_id: Option<AiProviderId>,
        model: Option<String>,
    ) -> bool {
        let mut next = self.book.clone();
        if !next.set_conversation_model(id, provider_id, model) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Updates persisted assistant mode (`Some(true)` = Assistant, `Some(false)` = Pure Chat) (R3).
    pub fn set_conversation_assistant_mode(
        &mut self,
        id: &str,
        assistant_mode: Option<bool>,
    ) -> bool {
        let mut next = self.book.clone();
        if !next.set_conversation_assistant_mode(id, assistant_mode) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Clears only the messages inside conversation `id`, preserving its thread
    /// title, scope, model binding, assistant mode, and monotonic `next_message_id` (R4).
    pub fn clear_conversation_messages(&mut self, id: &str, now_unix: u64) -> bool {
        let mut next = self.book.clone();
        if !next.clear_conversation_messages(id, now_unix) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Renames a conversation thread and persists locally (R4).
    pub fn rename_thread(&mut self, id: &str, title: impl Into<String>) -> bool {
        let mut next = self.book.clone();
        if !next.rename_thread(id, title) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Deletes one conversation thread by id and persists locally (R4).
    pub fn delete_thread(&mut self, id: &str) -> bool {
        let mut next = self.book.clone();
        if !next.delete_thread(id) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Apply a complete turn or a compaction in one store replacement. A crash
    /// cannot leave the history between clearing the old messages and adding
    /// their replacements. Compute the wire context on the same snapshot.
    pub(crate) fn update<R>(&mut self, change: impl FnOnce(&mut AiHistoryBook) -> R) -> R {
        let mut next = self.book.clone();
        let result = change(&mut next);
        self.commit(next);
        result
    }

    /// Whether no local history is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.book.is_empty()
    }

    /// Reload without overwriting an unreadable file. Merge provisional chats
    /// only after a successful read. A conflict leaves both copies untouched.
    pub fn reload_after_read_problem(&mut self) -> bool {
        if self.read_problem.is_none() {
            return true;
        }
        let mut book = match self.store.load() {
            Ok(book) => book,
            Err(error) => {
                self.read_problem = Some(error.to_string());
                return false;
            }
        };
        let pending = !self.book.is_empty();
        if pending && let Err(reason) = book.append_distinct_threads(&self.book) {
            self.read_problem = Some(reason);
            return false;
        }
        self.read_problem = None;
        self.provisional = None;
        if pending {
            self.commit(book);
        } else {
            self.book = book;
            self.revision = self.revision.wrapping_add(1);
        }
        true
    }

    /// Saves the history again after a save failed, so a cause that went away (a full
    /// disk, a locked file) clears the warning. Returns whether the save worked.
    pub fn retry_write(&mut self) -> bool {
        if self.write_problem.is_none() {
            return true;
        }
        if self.read_problem.is_some() {
            return false;
        }
        self.write_problem = self
            .store
            .save(&self.book)
            .err()
            .map(|error| error.to_string());
        self.write_problem.is_none()
    }

    /// Load error message, if `ai_history.json` was corrupt or newer.
    #[must_use]
    pub fn read_problem(&self) -> Option<&str> {
        self.read_problem.as_deref()
    }

    /// Most recent save error, if any.
    #[must_use]
    pub fn write_problem(&self) -> Option<&str> {
        self.write_problem.as_deref()
    }

    /// Appends a message to a conversation and persists locally.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub fn push_message(
        &mut self,
        conversation_id: impl Into<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        let mut next = self.book.clone();
        next.push_message(conversation_id, provider_id, message);
        self.commit(next);
    }

    /// Appends a message to a conversation in `scope` and persists locally (R4).
    pub fn push_message_in_scope(
        &mut self,
        conversation_id: impl Into<String>,
        scope: Option<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        let mut next = self.book.clone();
        next.push_message_in_scope(conversation_id, scope, provider_id, message);
        self.commit(next);
    }

    /// Removes one conversation by id.
    #[allow(dead_code)]
    pub fn clear_conversation(&mut self, conversation_id: &str) {
        let mut next = self.book.clone();
        if next.clear_conversation(conversation_id) {
            self.commit(next);
        }
    }

    /// Clears all device-local AI history.
    pub fn clear_all(&mut self) {
        let mut next = self.book.clone();
        next.clear_all();
        self.commit(next);
    }

    fn commit(&mut self, next: AiHistoryBook) {
        // The next turn and Retry must see the latest visible messages even
        // while the filesystem is unavailable. The store writes atomically,
        // so the last durable copy remains intact until a save succeeds.
        if self.read_problem.is_none() {
            self.write_problem = self.store.save(&next).err().map(|error| error.to_string());
        }
        self.book = next;
        self.revision = self.revision.wrapping_add(1);
    }
}

/// Default base URL for OpenAI Chat Completions and Responses APIs.
pub const OPENAI_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Default base URL for Anthropic Messages API.
pub const ANTHROPIC_DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";

/// Default base URL for DeepSeek OpenAI-compatible API.
pub const DEEPSEEK_DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";

/// Default loopback base URL for local Ollama OpenAI-compatible API.
pub const OLLAMA_DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";

/// Default base URL for OpenRouter OpenAI-compatible API.
pub const OPENROUTER_DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Default base URL for Google Gemini OpenAI-compatible API.
pub const GEMINI_DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

/// Protocol-linked default base URL used when switching protocol on an uncustomized URL (R5).
#[must_use]
pub const fn default_base_url_for_protocol(protocol: AiProtocol) -> &'static str {
    match protocol {
        AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses => OPENAI_DEFAULT_BASE_URL,
        AiProtocol::Anthropic => ANTHROPIC_DEFAULT_BASE_URL,
    }
}

/// Whether `url` is empty or still equals a protocol's built-in default URL.
#[must_use]
pub fn is_protocol_default_base_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty()
        || trimmed == OPENAI_DEFAULT_BASE_URL
        || trimmed == ANTHROPIC_DEFAULT_BASE_URL
}

/// Quick-fill vendor presets offered in the AI provider editor (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiProviderPreset {
    OpenAi,
    Anthropic,
    DeepSeek,
    OpenRouter,
    Gemini,
    Ollama,
    Custom,
}

impl AiProviderPreset {
    /// All presets in display order.
    pub const ALL: [Self; 7] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::DeepSeek,
        Self::OpenRouter,
        Self::Gemini,
        Self::Ollama,
        Self::Custom,
    ];

    /// Protocol associated with this preset.
    #[must_use]
    pub const fn protocol(self) -> AiProtocol {
        match self {
            Self::Anthropic => AiProtocol::Anthropic,
            Self::OpenAi
            | Self::DeepSeek
            | Self::OpenRouter
            | Self::Gemini
            | Self::Ollama
            | Self::Custom => AiProtocol::OpenAiCompatible,
        }
    }

    /// Default Base URL for this preset (`None` for Custom).
    #[must_use]
    pub const fn base_url(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some(OPENAI_DEFAULT_BASE_URL),
            Self::Anthropic => Some(ANTHROPIC_DEFAULT_BASE_URL),
            Self::DeepSeek => Some(DEEPSEEK_DEFAULT_BASE_URL),
            Self::OpenRouter => Some(OPENROUTER_DEFAULT_BASE_URL),
            Self::Gemini => Some(GEMINI_DEFAULT_BASE_URL),
            Self::Ollama => Some(OLLAMA_DEFAULT_BASE_URL),
            Self::Custom => None,
        }
    }

    /// Suggested default display name for this preset (`None` for Custom).
    #[must_use]
    pub const fn default_name(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("OpenAI"),
            Self::Anthropic => Some("Anthropic"),
            Self::DeepSeek => Some("DeepSeek"),
            Self::OpenRouter => Some("OpenRouter"),
            Self::Gemini => Some("Gemini"),
            Self::Ollama => Some("Ollama"),
            Self::Custom => None,
        }
    }

    /// Example model placeholder hint for this preset (`None` uses the localized generic hint).
    #[must_use]
    pub const fn model_placeholder(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("gpt-4.1"),
            Self::Anthropic => Some("claude-sonnet-4-20250514"),
            Self::DeepSeek => Some("deepseek-chat"),
            Self::OpenRouter => Some("openai/gpt-4.1-mini"),
            Self::Gemini => Some("gemini-2.5-flash"),
            Self::Ollama => Some("qwen2.5-coder:7b"),
            Self::Custom => None,
        }
    }

    /// Whether `name` matches one of the built-in preset default names.
    #[must_use]
    pub fn is_default_name(name: &str) -> bool {
        let trimmed = name.trim();
        trimmed.is_empty()
            || Self::ALL
                .into_iter()
                .filter_map(Self::default_name)
                .any(|preset_name| preset_name.eq_ignore_ascii_case(trimmed))
    }

    /// Debug selector suffix for this preset chip.
    #[must_use]
    pub const fn selector(self) -> &'static str {
        match self {
            Self::OpenAi => "settings.ai.preset.openai",
            Self::Anthropic => "settings.ai.preset.anthropic",
            Self::DeepSeek => "settings.ai.preset.deepseek",
            Self::OpenRouter => "settings.ai.preset.openrouter",
            Self::Gemini => "settings.ai.preset.gemini",
            Self::Ollama => "settings.ai.preset.ollama",
            Self::Custom => "settings.ai.preset.custom",
        }
    }

    /// Infers the matching preset from an existing provider's protocol and base URL.
    #[must_use]
    pub fn infer(protocol: AiProtocol, base_url: &str) -> Self {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed == ANTHROPIC_DEFAULT_BASE_URL && protocol == AiProtocol::Anthropic {
            Self::Anthropic
        } else if trimmed == DEEPSEEK_DEFAULT_BASE_URL && protocol == AiProtocol::OpenAiCompatible {
            Self::DeepSeek
        } else if trimmed == OPENROUTER_DEFAULT_BASE_URL && protocol == AiProtocol::OpenAiCompatible
        {
            Self::OpenRouter
        } else if trimmed == GEMINI_DEFAULT_BASE_URL && protocol == AiProtocol::OpenAiCompatible {
            Self::Gemini
        } else if trimmed == OLLAMA_DEFAULT_BASE_URL && protocol == AiProtocol::OpenAiCompatible {
            Self::Ollama
        } else if trimmed == OPENAI_DEFAULT_BASE_URL
            && matches!(
                protocol,
                AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses
            )
        {
            Self::OpenAi
        } else {
            Self::Custom
        }
    }
}

/// Transient model-discovery state inside the AI provider editor.
#[derive(Clone, Debug)]
pub enum AiModelsFetchState {
    /// Querying `GET .../models` in a background thread.
    Running {
        request_id: u64,
        cancel: Arc<AtomicBool>,
    },
    /// Discovery succeeded with a sorted list of model ids.
    Loaded { models: Vec<String> },
    /// Discovery failed with a secret-redacted diagnostic message.
    Failed { message: String },
    /// Fetching with this provider's stored API key requires unlocking the Vault first.
    VaultLocked,
}

/// Transient connection-probe state inside the AI provider editor (R5).
#[derive(Clone, Debug)]
pub enum AiConnectionTestState {
    /// A probe request is currently running in a background thread.
    Running {
        request_id: u64,
        cancel: Arc<AtomicBool>,
    },
    /// Probe succeeded in `elapsed_ms` milliseconds.
    Succeeded { elapsed_ms: u64 },
    /// Probe failed with a secret-redacted diagnostic message.
    Failed { message: String },
    /// Testing this existing provider's stored API key requires unlocking the Vault first.
    VaultLocked,
}

/// Non-secret values an AI provider editor started with. The typed key is never
/// included: dirty tracking only asks whether a new secret was entered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderOriginal {
    pub name: String,
    pub protocol: AiProtocol,
    pub base_url: String,
    pub model: String,
    pub models: Vec<String>,
    pub max_output_limit: String,
    pub reasoning_effort: Option<AiReasoningEffort>,
    pub clear_api_key: bool,
    pub allow_insecure_http: bool,
}

/// Non-secret invalidation keys. Focus, selection, scrolling and revealing a
/// masked field do not change the configuration a request was made against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProviderRevisions {
    name: u64,
    endpoint: u64,
    key: u64,
    model: u64,
    limit: u64,
}

/// Editor form state for adding or editing an AI provider in Settings (R2, R5).
pub struct AiProviderEditor {
    pub(crate) revisions: Option<ProviderRevisions>,
    pub(crate) http_focus: FocusHandle,
    pub(crate) reuse_focus: FocusHandle,
    pub(crate) clear_focus: FocusHandle,
    pub(crate) fetch_focus: FocusHandle,
    pub(crate) catalog_focus: FocusHandle,
    pub(crate) advanced_focus: FocusHandle,
    /// Permission to use a previously saved key at this edited URL only.
    pub(crate) reuse_key_from: Option<String>,
    /// Test (or stop testing), cancel and save, in visual order.
    pub action_focus: [FocusHandle; 3],
    /// Existing provider id, or `None` when adding a new provider.
    pub id: Option<AiProviderId>,
    /// Identity of this particular opening, including repeated edits of one provider.
    pub generation: u64,
    /// Currently selected vendor preset chip (for visual highlight and placeholder guidance).
    pub preset: AiProviderPreset,
    /// Display name field.
    pub name: Entity<TextField>,
    /// Wire protocol (`OpenAiCompatible`, `OpenAiResponses`, or `Anthropic`).
    pub protocol: AiProtocol,
    /// Base URL field.
    pub base_url: Entity<TextField>,
    /// Default model identifier field.
    pub model: Entity<TextField>,
    /// Additional selectable model identifiers associated with this provider (R2).
    pub models: Vec<String>,
    /// Inline input for adding a custom model ID to `models` (R2).
    pub custom_model_input: Entity<TextField>,
    /// Live filter text inside the scrollable fetched-model dropdown (R2).
    pub model_filter: Entity<TextField>,
    /// Whether the scrollable fetched-model dropdown is currently expanded (R2).
    pub model_dropdown_open: bool,
    pub(crate) catalog: model_catalog::ProviderCatalog,
    /// Optional max output limit text field (`1..=1_000_000`, R2).
    pub max_output_limit: Entity<TextField>,
    /// Optional reasoning effort selection (R2).
    pub reasoning_effort: Option<AiReasoningEffort>,
    /// Masked API key field (stored in encrypted `VaultStore`, never plaintext).
    pub api_key: Entity<TextField>,
    /// Whether the user explicitly checked "Remove stored API key" when editing.
    pub clear_api_key: bool,
    /// Explicit confirmation for non-loopback plaintext `http://` URLs (R5).
    pub allow_insecure_http: bool,
    /// Non-secret opening values used by the shared leave guard.
    pub original: AiProviderOriginal,
    /// Validation beside the name field.
    pub name_problem: Option<String>,
    /// Validation beside the base URL field.
    pub base_url_problem: Option<String>,
    /// Validation beside the model field.
    pub model_problem: Option<String>,
    /// Validation beside the max output limit field.
    pub max_output_problem: Option<String>,
    /// Shows additional models and generation settings.
    pub advanced: bool,
    /// Inline persistence error, or a validation error with no single field.
    pub problem: Option<String>,
    /// Transient connection test result or running probe handle (never affects `is_dirty`).
    pub test_state: Option<AiConnectionTestState>,
    /// Transient model-discovery result or running fetch handle (never affects `is_dirty`).
    pub models_state: Option<AiModelsFetchState>,
}

impl AiProviderEditor {
    pub(crate) fn sync_inputs(&mut self, cx: &gpui::App) -> bool {
        let current = ProviderRevisions {
            name: self.name.read(cx).revision(),
            endpoint: self.base_url.read(cx).revision(),
            key: self.api_key.read(cx).revision(),
            model: self.model.read(cx).revision(),
            limit: self.max_output_limit.read(cx).revision(),
        };
        let Some(old) = self.revisions.replace(current) else {
            return false;
        };
        if old == current {
            return false;
        }
        self.problem = None;
        if old.name != current.name {
            self.name_problem = None;
        }
        if old.model != current.model {
            self.model_problem = None;
            self.cancel_connection_test();
        }
        if old.limit != current.limit {
            self.max_output_problem = None;
        }
        if old.endpoint != current.endpoint {
            self.base_url_problem = None;
            // The HTTP exception was granted to the previous URL only.
            self.allow_insecure_http = false;
        }
        if old.key != current.key {
            self.clear_api_key = false;
        }
        if old.endpoint != current.endpoint || old.key != current.key {
            self.reuse_key_from = None;
            self.cancel_requests();
        }
        true
    }

    /// Whether this opening differs from its non-secret baseline or holds a new key.
    pub fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.name.read(cx).text() != self.original.name
            || self.protocol != self.original.protocol
            || self.base_url.read(cx).text() != self.original.base_url
            || self.model.read(cx).text() != self.original.model
            || self.models != self.original.models
            || !self.custom_model_input.read(cx).text().trim().is_empty()
            || self.max_output_limit.read(cx).text() != self.original.max_output_limit
            || self.reasoning_effort != self.original.reasoning_effort
            || self.clear_api_key != self.original.clear_api_key
            || self.allow_insecure_http != self.original.allow_insecure_http
            || !self.api_key.read(cx).text().is_empty()
    }

    /// Cancels any running connection test probe or model discovery request immediately.
    pub fn cancel_connection_test(&mut self) {
        if let Some(AiConnectionTestState::Running { cancel, .. }) = self.test_state.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    pub fn cancel_requests(&mut self) {
        self.cancel_connection_test();
        self.model_dropdown_open = false;
        self.catalog.reset();
        if let Some(AiModelsFetchState::Running { cancel, .. }) = self.models_state.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// What a tool call awaiting approval would do (R3, R4, R7).
pub enum AiPendingOperation {
    /// A write, exec, SFTP or connect operation.
    Write(ApprovalOperation),
    /// A terminal read the tool policy wants approved call by call (`ReadTerminal`
    /// set to ask).
    Read {
        /// The read tool's name.
        tool_name: String,
        /// The session the tool reads.
        session_id: String,
        /// The session's label shown on the card.
        session_label: String,
        /// The parsed tool arguments, run as they are once approved.
        args: serde_json::Value,
    },
    /// An external MCP client tool invocation (`mcp__<slug>__<tool>`, R7).
    ExternalMcp {
        /// Owning external MCP server identifier.
        server_id: ExternalMcpServerId,
        /// Display name of the external MCP server.
        server_name: String,
        /// Transport label (`"stdio"` or `"streamable_http"`).
        transport_label: String,
        /// Namespaced tool name (`mcp__<slug>__<tool>`).
        namespaced_name: String,
        /// Raw tool name advertised by the external server.
        raw_tool_name: String,
        /// Parsed JSON arguments passed to `tools/call`.
        args: serde_json::Value,
        /// Secret-redacted preview of `args` displayed on the approval card.
        redacted_args: String,
    },
}

impl AiPendingOperation {
    /// The tool the model called.
    #[must_use]
    pub fn tool_name(&self) -> &str {
        match self {
            Self::Write(operation) => operation.tool_name(),
            Self::Read { tool_name, .. } => tool_name,
            Self::ExternalMcp {
                namespaced_name, ..
            } => namespaced_name,
        }
    }
}

/// The risk of a read waiting for approval: reads change nothing.
#[must_use]
pub fn ai_read_approval_risk() -> ApprovalRiskAssessment {
    ApprovalRiskAssessment {
        level: ApprovalRiskLevel::Standard,
        reasons: Vec::new(),
    }
}

impl AiPendingOperation {
    /// Always use the session captured at preflight, even after switching tabs.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Read { session_id, .. } => Some(session_id),
            Self::Write(op) => op.session_id(),
            Self::ExternalMcp { .. } => None,
        }
    }
}

/// A file selected for one composer. Only the matching ticket can add it.
pub(crate) struct IncomingFile {
    pub ticket: Uuid,
    pub conversation: String,
    pub path: String,
    pub source: shellune_ai::FileContextSource,
    pub session_label: Option<String>,
    pub origin: Option<shellune_core::EventTag>,
    pub download: Option<u64>,
}

/// One remote file write inside a unified Multi-File Diff Review approval batch (R6).
pub struct AiMultiFileApprovalItem {
    /// Original tool call requested by the model.
    pub call: AiToolCall,
    /// Structured `SftpWriteFile` operation.
    pub operation: ApprovalOperation,
    /// Target-pane approval context.
    pub context: ApprovalContext,
    /// Live risk assessment (re-evaluated whenever the user edits the content).
    pub risk: ApprovalRiskAssessment,
    /// Preflight diff preview + original baseline for live re-diff.
    pub sftp_write_preview: SftpWritePreview,
    /// Current structured SFTP write diff (recomputed live on edits).
    pub sftp_write_diff: SftpWriteDiff,
    /// Inline content editor for this file.
    pub payload_editor: Entity<TextArea>,
    /// Shared by the displayed preview and its decision. Unedited content
    /// stays in the request, so large files are not copied on each frame.
    pub edited: Option<Arc<str>>,
    /// Whether this file is selected for approval (`true`) or rejection (`false`).
    pub approved: bool,
    /// Exact high-risk edited content displayed for a second confirmation.
    pub recheck: Option<String>,
    /// Session generation tag captured at preflight.
    pub session_tag: Option<shellune_core::EventTag>,
}

/// Unified Multi-File Diff Review batch grouping contiguous `sftp_write_file` calls (R6).
pub struct AiMultiFileApprovalBatch {
    /// Ordered files in this review batch.
    pub items: Vec<AiMultiFileApprovalItem>,
    /// Currently selected file index in the preview pane.
    pub selected_index: usize,
    /// Whether the selected file is currently being edited inline.
    pub editing: bool,
    /// Whether long diffs are expanded.
    pub expanded: bool,
    /// The file list and selected change scroll independently.
    pub files_scroll: ScrollHandle,
    pub body_scroll: ScrollHandle,
    pub file_focus: FocusHandle,
    /// Focus handle for Escape handling inside the review card.
    pub review_focus: FocusHandle,
    /// Focus handle for the deny button.
    pub deny_focus: FocusHandle,
    /// Optional deny reason input shared when denying the batch.
    pub deny_reason: Entity<TextField>,
    /// Timestamp when the batch review opened.
    pub started_at: Instant,
}

impl AiMultiFileApprovalBatch {
    /// Number of files currently toggled as approved.
    #[must_use]
    pub fn approved_count(&self) -> usize {
        self.items.iter().filter(|item| item.approved).count()
    }

    /// Currently selected file item.
    #[must_use]
    pub fn selected(&self) -> Option<&AiMultiFileApprovalItem> {
        self.items.get(self.selected_index)
    }
}

/// One tool call awaiting inline human approval inside a Chat turn (R3, R4).
pub struct AiPendingToolApproval {
    pub input_revision: Option<u64>,
    /// A session ID survives reconnect, but its process generation changes.
    pub session_tag: Option<shellune_core::EventTag>,
    /// Per-request handle prevents a new approval from inheriting the old offset.
    pub body_scroll: ScrollHandle,
    pub body_focus: FocusHandle,
    /// Lets the window Escape handler leave the review before closing the AI panel.
    pub review_focus: FocusHandle,
    pub deny_focus: FocusHandle,
    pub editing: bool,
    pub options_open: bool,
    pub expanded: bool,
    pub reason_open: bool,
    /// Exact high-risk edit that was displayed for a second review.
    pub recheck: Option<String>,
    /// Original tool call requested by the model.
    pub call: AiToolCall,
    /// Structured operation details shown to the user.
    pub operation: AiPendingOperation,
    /// Target-pane context (including `is_alternate_screen` for TUI protection).
    pub context: ApprovalContext,
    /// Live risk assessment (re-evaluated whenever the user edits the payload).
    pub risk: ApprovalRiskAssessment,
    /// Optional preflight SFTP write diff preview + original remote baseline for live re-diff (R7).
    pub sftp_write_preview: Option<SftpWritePreview>,
    /// Current structured SFTP write diff (recomputed live when editing `SftpWriteFile`, R7).
    pub sftp_write_diff: Option<SftpWriteDiff>,
    /// Optional execution options (e.g. wait-for-completion for `execute_terminal_command`).
    pub execute_options: Option<ExecuteCommandOptions>,
    /// Inline payload editor for editable operations (`insert_terminal_text`,
    /// `execute_terminal_command`, `create_note`, `update_note`, `append_note`, `sftp_write_file`).
    pub payload_editor: Option<Entity<TextArea>>,
    /// Optional deny reason input fed back to the model when the user denies.
    pub deny_reason: Entity<TextField>,
    /// Timestamp when the tool call started awaiting approval.
    pub started_at: Instant,
}

/// Active streaming AI request and multi-step tool loop state for one conversation (R2, R3, R4).
pub struct AiStreamState {
    /// Monotonic request identifier to ignore stale events after cancellation.
    pub request_id: u64,
    /// Cooperative cancellation flag shared with the active background SSE reader.
    pub cancel: Arc<AtomicBool>,
    /// Conversation thread key receiving the response.
    pub conversation_id: String,
    /// Scope key (`"global"`, `"host:<uuid>"`, or `"session:<uuid>"`) owning this thread.
    pub scope: String,
    /// Active session id where this stream was started, if any (for Jump to active chat).
    pub session_id: Option<SessionId>,
    /// Cloned provider config snapshot for multi-step tool rounds.
    pub provider: AiProviderConfig,
    /// Effective model identifier used for this turn.
    pub model_name: String,
    /// Optional API key kept in memory strictly for this turn's multi-step tool rounds.
    pub api_key: Option<SecretString>,
    /// Whether this turn is running in Troubleshooting Assistant mode (with internal tools).
    pub assistant_mode: bool,
    /// Assembled system prompt used across all rounds of this turn.
    pub system_prompt: String,
    /// Wire messages accumulated across rounds in this user turn (prior history +
    /// user prompt + assistant tool_calls + tool results).
    pub wire_messages: Vec<ChatMessage>,
    /// Number of tool execution rounds completed in this turn (bounded by [`AI_MAX_TOOL_STEPS`]).
    pub step_count: usize,
    /// Redacted summaries of internal tool calls executed during this turn.
    pub tool_records: Vec<AiStoredToolRecord>,
    /// Expanded state of live inline tool call cards while streaming.
    pub tool_cards_expanded: HashSet<usize>,
    /// Remaining tool calls from the latest assistant response waiting to run.
    pub pending_calls: VecDeque<AiToolCall>,
    /// Write/exec/SFTP/connect tool currently paused for human approval.
    pub current_approval: Option<AiPendingToolApproval>,
    /// Contiguous multi-file `sftp_write_file` batch awaiting unified Diff review (R6).
    pub current_multi_file_approval: Option<AiMultiFileApprovalBatch>,
    /// Structured multi-step execution plan tracked across tool calls in this turn (R6).
    pub plan: Option<AiExecutionPlan>,
    /// Whether the live execution plan card is expanded.
    pub plan_expanded: Option<bool>,
    /// Whether the user requested cancelling remaining unexecuted plan steps (R6).
    pub cancel_remaining_requested: bool,
    /// Name of an async internal tool currently executing (e.g. SFTP, command wait, connect_host).
    pub running_tool: Option<String>,
    /// Tool name currently streaming its JSON arguments from the model, if any.
    pub streaming_tool_name: Option<String>,
    /// Approximate argument bytes streamed so far for `streaming_tool_name`.
    pub streaming_tool_bytes: usize,
    /// Summed token usage across all LLM rounds of this turn, when reported by the provider.
    pub accumulated_usage: Option<AiTokenUsage>,
    /// Most recent single-round provider token usage (actual context window occupancy,
    /// distinct from cumulative multi-round `accumulated_usage`).
    pub last_round_usage: Option<AiTokenUsage>,
    /// Number of automatic in-loop wire compactions performed during this turn.
    pub wire_compactions: usize,
    /// Most recent provider finish reason observed during this turn.
    pub last_finish_reason: Option<FinishReason>,
    /// Accumulated assistant text received so far across rounds.
    pub partial: String,
    /// Assistant text accumulated in the current LLM round only.
    pub round_partial: String,
    /// Accumulated reasoning/thinking text received so far, if the model emits it.
    pub thinking: String,
    /// User override for the live streaming thought process disclosure:
    /// `None` = auto (expanded during thinking-only phase, collapsed once answer text arrives),
    /// `Some(bool)` = explicit user toggle (fixes inverted-state collapse bug, R4).
    pub thinking_expanded: Option<bool>,
    /// Cached parsed Markdown AST for `partial`, invalidated only when `partial.len()` grows.
    cached_markdown: RefCell<(usize, Rc<Vec<MdBlock>>)>,
    /// Last time a streaming delta triggered a full UI repaint (for frame pacing).
    pub last_paint: Option<Instant>,
    /// Whether a throttled flush timer is already scheduled to paint buffered deltas.
    pub paint_scheduled: bool,
}

impl AiStreamState {
    /// Creates a fresh streaming state for one conversation turn.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        request_id: u64,
        cancel: Arc<AtomicBool>,
        conversation_id: String,
        scope: String,
        session_id: Option<SessionId>,
        provider: AiProviderConfig,
        model_name: String,
        api_key: Option<SecretString>,
        assistant_mode: bool,
        system_prompt: String,
        wire_messages: Vec<ChatMessage>,
    ) -> Self {
        Self {
            request_id,
            cancel,
            conversation_id,
            scope,
            session_id,
            provider,
            model_name,
            api_key,
            assistant_mode,
            system_prompt,
            wire_messages,
            step_count: 0,
            tool_records: Vec::new(),
            tool_cards_expanded: HashSet::new(),
            pending_calls: VecDeque::new(),
            current_approval: None,
            current_multi_file_approval: None,
            plan: None,
            plan_expanded: None,
            cancel_remaining_requested: false,
            running_tool: None,
            streaming_tool_name: None,
            streaming_tool_bytes: 0,
            accumulated_usage: None,
            last_round_usage: None,
            wire_compactions: 0,
            last_finish_reason: None,
            partial: String::new(),
            round_partial: String::new(),
            thinking: String::new(),
            thinking_expanded: None,
            cached_markdown: RefCell::new((0, Rc::new(Vec::new()))),
            last_paint: None,
            paint_scheduled: false,
        }
    }

    /// Whether the live streaming thought disclosure should currently render expanded.
    #[must_use]
    pub fn is_thinking_expanded(&self) -> bool {
        let thinking_only = !self.thinking.trim().is_empty() && self.partial.trim().is_empty();
        self.thinking_expanded.unwrap_or(thinking_only)
    }

    /// Toggles the live streaming thought disclosure cleanly, even during thinking-only phase.
    pub fn toggle_thinking_expanded(&mut self) {
        let current = self.is_thinking_expanded();
        self.thinking_expanded = Some(!current);
    }

    /// Merges one round's provider token usage into `accumulated_usage` and updates
    /// `last_round_usage` with the latest single-request context occupancy.
    pub fn add_usage(&mut self, usage: AiTokenUsage) {
        self.last_round_usage = Some(usage);
        let entry = self.accumulated_usage.get_or_insert(AiTokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
        });
        entry.input_tokens = entry.input_tokens.saturating_add(usage.input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(usage.output_tokens);
        entry.total_tokens = entry.total_tokens.saturating_add(usage.total_tokens);
    }

    /// Returns parsed Markdown blocks for the current `partial` text, reusing the
    /// cached AST whenever `partial` has not grown since the last render.
    #[must_use]
    pub fn parsed_partial(&self) -> Rc<Vec<MdBlock>> {
        let len = self.partial.len();
        let mut cache = self.cached_markdown.borrow_mut();
        if cache.0 != len {
            cache.1 = Rc::new(parse_markdown(&self.partial));
            cache.0 = len;
        }
        Rc::clone(&cache.1)
    }

    /// Signals immediate cancellation of the in-flight streaming request.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Appends one or more requested tool calls into the turn's tracked execution plan (R6).
    pub fn record_plan_calls(&mut self, calls: &[AiToolCall]) {
        if calls.is_empty() {
            return;
        }
        let plan = self.plan.get_or_insert_with(AiExecutionPlan::default);
        for call in calls {
            plan.steps.push(AiPlanStep {
                call_id: Some(call.id.clone()),
                tool_name: call.name.clone(),
                // Arguments may contain credentials or private command text.
                // Only the reviewed, redacted record can supply extra detail.
                title: call.name.clone(),
                status: AiPlanStepStatus::Pending,
                summary: None,
            });
        }
    }

    /// Updates the lifecycle status and optional redacted summary of one plan step by `call_id` (R6).
    pub fn set_plan_step_status(
        &mut self,
        call_id: &str,
        status: AiPlanStepStatus,
        summary: Option<String>,
    ) {
        let Some(plan) = self.plan.as_mut() else {
            return;
        };
        if let Some(step) = plan
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.call_id.as_deref() == Some(call_id))
        {
            step.status = status;
            if let Some(text) = summary.filter(|s| !s.trim().is_empty()) {
                step.summary = Some(text);
            }
        }
    }

    /// Marks all remaining `Pending` / `AwaitingApproval` plan steps as `Skipped`,
    /// drains unexecuted `pending_calls`, and preserves all completed results (R6).
    pub fn cancel_remaining_plan_steps(&mut self) -> Vec<AiToolCall> {
        self.cancel_remaining_requested = true;
        if let Some(plan) = self.plan.as_mut() {
            plan.cancelled_remaining = true;
            for step in &mut plan.steps {
                if matches!(
                    step.status,
                    AiPlanStepStatus::Pending | AiPlanStepStatus::AwaitingApproval
                ) {
                    step.status = AiPlanStepStatus::Skipped;
                }
            }
        }
        self.pending_calls.drain(..).collect()
    }
}

/// Scope filter for the full-screen Chat conversation sidebar (R4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiScopeFilter {
    #[default]
    All,
    Global,
    Hosts,
    Sessions,
}

/// Inspectors that share one floating surface above the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiInspectorKind {
    Usage,
    ExternalMcp,
}

pub struct AiInspector {
    pub kind: AiInspectorKind,
    pub scroll: ScrollHandle,
    pub focus: FocusHandle,
    pub close: FocusHandle,
}

/// Presentation surface for the Built-in AI Assistant body (R4, R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiSurfaceMode {
    /// Full-screen `Destination::Ai` workspace rendered inside `workspace_inset_sheet`.
    Fullscreen {
        /// Whether the wide Chrome conversation sidebar is currently visible beside the sheet.
        sidebar_visible: bool,
        /// Whether the viewport is below the sidebar breakpoint (uses an overlay drawer).
        narrow: bool,
    },
    /// Right-side docked panel beside an active terminal session.
    SidePanel,
    /// Standalone modal dialog (`Tool::Ai`).
    Modal,
}

impl AiSurfaceMode {
    /// Whether the transcript stretches to fill the available vertical height.
    #[must_use]
    pub const fn fills_height(self) -> bool {
        matches!(self, Self::Fullscreen { .. } | Self::SidePanel)
    }

    /// Whether the body is rendering inside the full-screen workspace sheet.
    #[must_use]
    pub const fn is_fullscreen(self) -> bool {
        matches!(self, Self::Fullscreen { .. })
    }

    /// Whether the wide conversation sidebar is visible beside the canvas.
    #[must_use]
    pub const fn sidebar_visible(self) -> bool {
        matches!(
            self,
            Self::Fullscreen {
                sidebar_visible: true,
                ..
            }
        )
    }

    /// Whether the canvas header should offer the inline thread switcher dropdown
    /// and compact `+` new-thread button (suppressed in fullscreen whenever the
    /// Chrome conversation sidebar is visible to avoid duplicate controls).
    #[must_use]
    pub const fn shows_inline_thread_switcher(self) -> bool {
        !self.sidebar_visible()
    }
}

/// Isolated composer draft preserved per conversation across thread/host switches (R4).
#[derive(Clone, Debug, Default)]
pub struct AiComposerDraft {
    /// Draft text in the prompt composer.
    pub text: String,
    /// Explicitly attached context chips for this conversation only.
    pub context: ExplicitContext,
    /// Index of the expanded chip preview card, if any.
    pub preview_chip: Option<usize>,
    /// User message index currently being edited via Edit & Resend, if any.
    pub editing_turn: Option<usize>,
    /// Snapshot of `(text, context)` before entering Edit & Resend, restored on cancel.
    pub edit_snapshot: Option<(String, ExplicitContext)>,
}

/// The last turn sent in a conversation, kept so a failed or stopped turn can be
/// sent again into the same conversation (R2, R3, R4).
#[derive(Clone, Debug, Default)]
pub struct AiLastRequest {
    /// The conversation the turn was asked in.
    pub conversation_id: String,
    /// The words of the prompt, trimmed.
    pub prompt: String,
    /// The context chips that went with it.
    pub chips: ExplicitContext,
    /// Why the turn failed (secret-redacted); `None` while running, after success, or when stopped.
    pub failure: Option<String>,
    /// Whether Retry is currently offered for this turn.
    pub retryable: bool,
    /// Whether the failure indicates the provider/model rejected tool calling (offers Pure Chat retry).
    pub unsupported_tools: bool,
    /// What kind of failure it was, for the short reason the notice opens with; kept in
    /// memory only, like the rest of the record (R9).
    pub failure_kind: Option<AiFailureKind>,
}

/// The kind of a failed AI turn, read from the client's structured error so the notice
/// can say in a few words what went wrong (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiFailureKind {
    /// The provider refused the key or its permissions.
    Auth,
    /// The provider limited the request rate; with the wait it asked for, if any.
    RateLimited {
        /// The `Retry-After` hint in seconds.
        retry_after: Option<u64>,
    },
    /// Connecting or waiting for the reply took too long.
    Timeout,
    /// The provider could not be reached.
    Network,
    /// The service is down for now (a 5xx status).
    ServiceUnavailable {
        /// The HTTP status.
        status: u16,
    },
    /// Another error status, or 0 for an error reported inside the stream.
    Provider {
        /// The HTTP status.
        status: u16,
    },
    /// The reply could not be read.
    InvalidResponse,
    /// The provider's settings are not usable.
    Config,
    /// Anything else.
    Other,
}

impl AiFailureKind {
    /// The kind of `error`.
    #[must_use]
    pub fn of(error: &shellune_ai::AiError) -> Self {
        use shellune_ai::AiError;
        match error {
            AiError::Authentication { .. } => Self::Auth,
            AiError::RateLimited {
                retry_after_secs, ..
            } => Self::RateLimited {
                retry_after: *retry_after_secs,
            },
            AiError::Timeout => Self::Timeout,
            AiError::Network { .. } => Self::Network,
            AiError::Provider { status, .. } if (500..600).contains(status) => {
                Self::ServiceUnavailable { status: *status }
            }
            AiError::Provider { status, .. } => Self::Provider { status: *status },
            AiError::InvalidResponse { .. } => Self::InvalidResponse,
            AiError::InvalidConfig { .. } | AiError::InsecureHttpNotConfirmed { .. } => {
                Self::Config
            }
            AiError::EmptyRequest | AiError::Cancelled => Self::Other,
        }
    }

    /// The short reason a failure notice opens with, in `locale`.
    #[must_use]
    pub fn reason(self, locale: Locale) -> String {
        let strings = copy::ai_ux::ai_ux_for(locale);
        match self {
            Self::Auth => strings.failure_auth.to_owned(),
            Self::RateLimited {
                retry_after: Some(secs),
            } => copy::fill(
                strings.failure_rate_limited_after,
                &[("secs", &secs.to_string())],
            ),
            Self::RateLimited { retry_after: None } => strings.failure_rate_limited.to_owned(),
            Self::Timeout => strings.failure_timeout.to_owned(),
            Self::Network => strings.failure_network.to_owned(),
            Self::ServiceUnavailable { status } => copy::fill(
                strings.failure_unavailable,
                &[("status", &status.to_string())],
            ),
            Self::Provider { status: 0 } => strings.failure_provider_stream.to_owned(),
            Self::Provider { status } => {
                copy::fill(strings.failure_provider, &[("status", &status.to_string())])
            }
            Self::InvalidResponse => strings.failure_invalid_response.to_owned(),
            Self::Config => strings.failure_config.to_owned(),
            Self::Other => strings.failure_other.to_owned(),
        }
    }
}

/// The least change of the transcript offset that counts as the reader scrolling,
/// in pixels; anything smaller is layout rounding.
const SCROLL_MOVED: f32 = 0.5;

/// Only one local history operation can be pending in the chat at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiHistoryAction {
    Clear,
    Delete,
    Regenerate(usize),
}

/// The two focus stops belong to this specific decision. Identifying the last
/// message also prevents a delayed click from touching newly arrived turns.
pub struct AiHistoryQuestion {
    pub action: AiHistoryAction,
    pub request_id: Option<u64>,
    pub conversation: String,
    pub count: usize,
    pub last_id: Option<u64>,
    pub cancel: FocusHandle,
    pub accept: FocusHandle,
}

impl AiHistoryQuestion {
    pub fn matches(&self, thread: &AiConversation) -> bool {
        self.conversation == thread.id
            && self.count == thread.messages.len()
            && self.last_id
                == self
                    .count
                    .checked_sub(1)
                    .and_then(|i| thread.message_id_at(i))
    }
}

/// A directory suggested by a live local pane. Only names are collected and
/// no files are read unless the user chooses one.
pub(crate) struct MentionDirectory {
    pub ticket: Uuid,
    pub session: shellune_core::EventTag,
    pub report: shellune_terminal::WorkingDirectory,
    pub names: Vec<std::ffi::OsString>,
}

/// Interactive state of the Built-in AI Assistant panel & full-screen workspace (R1–R4, R10).
pub struct AiPanelState {
    /// Per-conversation `(provider_id, model)` selection, including unpersisted drafts (R2).
    pub draft_models: HashMap<String, (AiProviderId, String)>,
    /// Per-conversation assistant mode (`true` = Troubleshooting Assistant, `false` = Pure Chat) (R3).
    pub draft_assistant_modes: HashMap<String, bool>,
    /// Lazily allocated `"thread:<uuid>"` ids created via New Chat before first message send (R4).
    pub draft_threads: HashSet<String>,
    /// Active conversation thread id per scope (`"global"`, `"host:<uuid>"`, `"session:<uuid>"`, R4).
    pub active_threads: HashMap<String, String>,
    /// Cross-scope thread explicitly selected from the full-screen sidebar (R4).
    pub fullscreen_thread_override: Option<String>,
    /// Whether the full-screen conversation sidebar is open on wide viewports (R4).
    pub sidebar_open: bool,
    /// Whether the narrow-viewport overlay sidebar drawer is open (decoupled from wide `sidebar_open`, R4, R10).
    pub sidebar_drawer_open: bool,
    /// Active scope filter in the full-screen conversation sidebar (R4).
    pub sidebar_scope: AiScopeFilter,
    /// Global thread search field in the full-screen sidebar (R4).
    pub sidebar_search: Option<Entity<TextField>>,
    /// Scroll handle for the full-screen sidebar thread list.
    pub sidebar_scroll: ScrollHandle,
    /// The search target follows conversation IDs when concurrent replies reorder rows.
    pub sidebar_cursor: Option<String>,
    pub sidebar_menu_target: Option<String>,
    /// Only the first message index is cached. No message text is duplicated.
    pub sidebar_query: String,
    pub sidebar_matches: HashMap<String, usize>,
    pub sidebar_revision: u64,
    /// Whether in-chat search bar is open (R4).
    pub in_chat_find_open: bool,
    /// In-chat find text field (R4).
    pub in_chat_find: Option<Entity<TextField>>,
    /// Zero-based active match index inside the open in-chat find bar.
    pub in_chat_find_active: usize,
    /// Last query observed by the in-chat find bar (resets active index when query changes).
    pub in_chat_find_last_query: String,
    /// Reveal the active glyph range once on query change or explicit navigation.
    pub in_chat_find_reveal: bool,
    /// Only one composer inspector may be open at a time.
    pub inspector: Option<AiInspector>,
    /// Inline rename editor for a thread `(thread_id, input_field)` (R4).
    pub renaming_thread: Option<(String, Entity<TextField>)>,
    /// Inline confirmation for a local history change.
    pub history_question: Option<AiHistoryQuestion>,
    /// Whether Settings "Clear all local history" is awaiting inline confirmation (R4).
    pub pending_clear_all: bool,
    /// Exposes history and provider removal controls only on demand.
    pub manage_providers: bool,
    /// User message being edited for Edit & Resend: `(conversation_id, message_index)` (R4).
    pub editing_turn: Option<(String, usize)>,
    /// Snapshot of `(text, context)` saved before entering Edit & Resend, restored on cancel (R4).
    pub edit_snapshot: Option<(String, ExplicitContext)>,
    /// Per-conversation isolated composer drafts (`text`, `context`, `preview_chip`, `editing_turn`) (R4).
    pub drafts: HashMap<String, AiComposerDraft>,
    /// Conversation id currently mirrored in the live `prompt` / `context` fields.
    pub draft_conversation: Option<String>,
    pub(crate) incoming_files: Vec<IncomingFile>,
    pub(crate) chip_scroll: ScrollHandle,
    pub(crate) preview_scroll: ScrollHandle,
    pub(crate) preview_format: bool,
    /// Explicitly attached context chips for the active conversation.
    pub(crate) context: ActiveContext,
    /// Index of the attached context chip whose inline preview card is currently expanded (R5).
    pub preview_chip: Option<usize>,
    /// Highlighted row inside the `/` slash command popover (R4).
    pub slash_highlight: usize,
    /// Scroll handle for the `/` slash command popover list.
    pub slash_scroll: ScrollHandle,
    /// Composer text for which the user explicitly dismissed the `/` slash menu with Escape.
    pub slash_dismissed_text: Option<String>,
    /// Highlighted row inside the `@` multi-context mention popover (R7).
    pub mention_highlight: usize,
    /// Composer text for which the user explicitly dismissed the `@` mention menu with Escape.
    pub mention_dismissed_text: Option<String>,
    /// Scroll handle for the `@` mention popover list (R7).
    pub mention_scroll: ScrollHandle,
    pub(crate) mention_directory: Option<MentionDirectory>,
    /// Last observed non-empty state of `prompt`, so typing normal text does not trigger
    /// full-window re-renders on every keystroke.
    pub prompt_has_text: bool,
    /// Last observed `/` slash-command active state of `prompt`.
    pub prompt_slash_active: bool,
    /// Last observed `@` mention active state of `prompt` (R7).
    pub prompt_mention_active: bool,
    pub(crate) suggestion_prefix: Option<String>,
    /// Last observed rough token estimate of `prompt`, driving live context-budget updates (R5).
    pub prompt_estimated_tokens: u64,
    /// Multi-line prompt composer (lazily created with GPUI context).
    pub prompt: Option<Entity<TextArea>>,
    /// Concurrent in-flight streaming requests, keyed by `conversation_id` (R4).
    pub streams: HashMap<String, AiStreamState>,
    /// Monotonic counter for stream request ids.
    pub next_request_id: u64,
    /// Per-conversation start errors (no provider, locked Vault, etc.).
    pub start_errors: HashMap<String, String>,
    /// Per-conversation last turn records (for Retry and failure display).
    pub last_requests: HashMap<String, AiLastRequest>,
    /// Conversations whose failure notice shows its raw, redacted details (R9).
    pub failure_details_open: HashSet<String>,
    /// Strictly in-memory per-conversation allowlist of non-high-risk write tool names
    /// granted via "Approve & allow in this chat" (never persisted to disk, R3, R11).
    pub session_allowed_tools: HashMap<String, HashSet<String>>,
    /// Whether the transcript follows new text down.
    pub follow_bottom: bool,
    /// Whether text arrived while the reader was away from the end.
    pub unread_while_scrolled: bool,
    /// The conversation the scroll/unread marks describe.
    pub transcript_conversation: Option<String>,
    /// The surface the transcript was last drawn on (side panel, full screen or
    /// dialog), so a move between them keeps the reader's place (R4).
    pub transcript_surface: Option<std::mem::Discriminant<AiSurfaceMode>>,
    /// The message a move between surfaces scrolls to the top once more on the next
    /// frame, when the new viewport has been measured.
    pub place_anchor: Option<usize>,
    /// Scroll handle for the conversation transcript.
    pub scroll: ScrollHandle,
    /// Physical layout evidence for the offscreen capture scenarios.
    #[cfg(feature = "ui-capture")]
    pub(crate) capture_tail: Rc<ChatTail>,
    /// Keyboard focus of the transcript, reached from the composer by Shift+Tab.
    pub transcript_focus: Option<FocusHandle>,
    /// Last offset observed while deciding whether the reader follows the end.
    pub last_scroll_offset: Pixels,
    /// The conversation whose empty page the transcript last drew. The empty page opens
    /// at its top - its heading and what is sent - so a draw of a different empty
    /// page, or of one that just became empty, starts at offset 0 (R11).
    pub empty_page_conversation: Option<String>,
    /// Message index - a question or a reply - the keyboard is on while the transcript
    /// has the keys (R7).
    pub keyboard_reply: Option<(String, usize)>,
    /// Whether the transcript had the keyboard when the window was last drawn.
    pub transcript_has_keys: bool,
    /// In-memory attached context chips keyed by stable `(conversation_id, message_id)` (R4).
    pub turn_contexts: HashMap<(String, u64), ExplicitContext>,
    /// In-memory reasoning/thinking text keyed by stable `(conversation_id, message_id)` (R4).
    pub turn_thinking: HashMap<(String, u64), String>,
    /// Expanded state of completed replies' thought process disclosures keyed by `(conv_id, message_id)`.
    pub thinking_expanded: HashMap<(String, u64), bool>,
    /// Expanded state of completed replies' inline tool call cards keyed by `(conv_id, message_id, tool_idx)`.
    pub tool_cards_expanded: HashMap<(String, u64, usize), bool>,
    /// Expanded state of completed replies' execution plan cards keyed by `(conv_id, message_id)` (R6).
    pub plan_cards_expanded: HashMap<(String, u64), bool>,
    /// Settings -> Global system rule editor (lazily created).
    pub settings_global_rule: Option<Entity<TextArea>>,
    /// Settings -> Per-host rule form: target host id when editing/adding.
    pub settings_host_rule_host: Option<HostId>,
    /// Settings -> Per-host rule form: prompt editor.
    pub settings_host_rule_prompt: Option<Entity<TextArea>>,
    /// Settings -> Per-host rule inline validation error.
    pub settings_host_rule_problem: Option<String>,
    /// Settings -> Custom slash template editor: `None` = closed, `Some(None)` = new, `Some(Some(id))` = edit.
    pub settings_slash_editing: Option<Option<String>>,
    /// Settings -> Custom slash template command field.
    pub settings_slash_cmd: Option<Entity<TextField>>,
    /// Settings -> Custom slash template title field.
    pub settings_slash_title: Option<Entity<TextField>>,
    /// Settings -> Custom slash template prompt area.
    pub settings_slash_prompt: Option<Entity<TextArea>>,
    /// Settings -> Custom slash template inline validation error.
    pub settings_slash_problem: Option<String>,
}

impl Default for AiPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl AiPanelState {
    /// Creates an empty AI panel state with zero attached context chips.
    #[must_use]
    pub fn new() -> Self {
        Self {
            draft_models: HashMap::new(),
            draft_assistant_modes: HashMap::new(),
            draft_threads: HashSet::new(),
            active_threads: HashMap::new(),
            fullscreen_thread_override: None,
            sidebar_open: true,
            sidebar_drawer_open: false,
            sidebar_scope: AiScopeFilter::All,
            sidebar_search: None,
            sidebar_scroll: ScrollHandle::new(),
            sidebar_cursor: None,
            sidebar_menu_target: None,
            sidebar_query: String::new(),
            sidebar_matches: HashMap::new(),
            sidebar_revision: 0,
            in_chat_find_open: false,
            in_chat_find: None,
            in_chat_find_active: 0,
            in_chat_find_last_query: String::new(),
            in_chat_find_reveal: false,
            inspector: None,
            renaming_thread: None,
            history_question: None,
            pending_clear_all: false,
            manage_providers: false,
            editing_turn: None,
            edit_snapshot: None,
            drafts: HashMap::new(),
            draft_conversation: None,
            context: ActiveContext::default(),
            incoming_files: Vec::new(),
            chip_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            preview_format: false,
            preview_chip: None,
            slash_highlight: 0,
            slash_scroll: ScrollHandle::new(),
            slash_dismissed_text: None,
            mention_highlight: 0,
            mention_dismissed_text: None,
            mention_scroll: ScrollHandle::new(),
            mention_directory: None,
            prompt_has_text: false,
            prompt_slash_active: false,
            prompt_mention_active: false,
            suggestion_prefix: None,
            prompt_estimated_tokens: 0,
            prompt: None,
            streams: HashMap::new(),
            next_request_id: 1,
            start_errors: HashMap::new(),
            last_requests: HashMap::new(),
            failure_details_open: HashSet::new(),
            session_allowed_tools: HashMap::new(),
            follow_bottom: true,
            unread_while_scrolled: false,
            transcript_conversation: None,
            transcript_surface: None,
            place_anchor: None,
            scroll: ScrollHandle::new(),
            #[cfg(feature = "ui-capture")]
            capture_tail: Rc::default(),
            transcript_focus: None,
            last_scroll_offset: px(0.0),
            empty_page_conversation: None,
            keyboard_reply: None,
            transcript_has_keys: false,
            turn_contexts: HashMap::new(),
            turn_thinking: HashMap::new(),
            thinking_expanded: HashMap::new(),
            tool_cards_expanded: HashMap::new(),
            plan_cards_expanded: HashMap::new(),
            settings_global_rule: None,
            settings_host_rule_host: None,
            settings_host_rule_prompt: None,
            settings_host_rule_problem: None,
            settings_slash_editing: None,
            settings_slash_cmd: None,
            settings_slash_title: None,
            settings_slash_prompt: None,
            settings_slash_problem: None,
        }
    }

    /// Resets `@` mention keyboard highlight to row 0 and scrolls the popover list back to top.
    pub fn reset_mention_navigation(&mut self) {
        self.mention_highlight = 0;
        self.mention_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        self.mention_scroll.scroll_to_item(0);
    }

    /// Removes cached per-turn metadata for `conversation_id` whose stable message id
    /// is greater than or equal to `from_message_id` (R4).
    pub fn prune_turn_metadata(&mut self, conversation_id: &str, from_message_id: u64) {
        self.turn_contexts
            .retain(|(conv, mid), _| conv != conversation_id || *mid < from_message_id);
        self.turn_thinking
            .retain(|(conv, mid), _| conv != conversation_id || *mid < from_message_id);
        self.thinking_expanded
            .retain(|(conv, mid), _| conv != conversation_id || *mid < from_message_id);
        self.tool_cards_expanded
            .retain(|(conv, mid, _), _| conv != conversation_id || *mid < from_message_id);
        self.plan_cards_expanded
            .retain(|(conv, mid), _| conv != conversation_id || *mid < from_message_id);
    }

    /// Attaches `chip` only if no semantically identical chip is already attached.
    /// Returns `true` when added, `false` when deduplicated.
    pub fn push_context_chip_dedup(&mut self, chip: ContextChip) -> bool {
        let duplicate = self
            .context
            .chips()
            .iter()
            .any(|existing| chips_same_identity(existing, &chip));
        if duplicate {
            return false;
        }
        self.context.push(chip);
        self.chip_scroll.scroll_to_bottom();
        true
    }

    /// Re-attaching the same file after a change refreshes its snapshot. An
    /// exception to redaction belongs to the old bytes only.
    pub(crate) fn remove_outdated_file(&mut self, chip: &ContextChip) -> bool {
        let ContextChip::File(new) = chip else {
            return false;
        };
        let outdated = self.context.chips().iter().position(|c| {
            chips_same_identity(c,chip) && matches!(c, ContextChip::File(old)
                if old.content != new.content || old.total_bytes != new.total_bytes || old.truncated != new.truncated)
        });
        outdated.is_some_and(|index| self.remove_context_chip(index))
    }

    pub(crate) fn set_preview_chip(&mut self, index: Option<usize>) {
        self.context.dismiss_preview();
        self.preview_chip = index;
        self.preview_scroll.set_offset(Default::default());
        self.preview_format = false;
    }

    /// Removes the chip at `index`, keeping `preview_chip` in bounds.
    pub fn remove_context_chip(&mut self, index: usize) -> bool {
        if self.context.remove(index).is_none() {
            return false;
        }
        if let Some(preview) = self.preview_chip {
            if preview == index {
                self.set_preview_chip(None);
            } else if preview > index {
                self.preview_chip = Some(preview - 1);
            }
        }
        true
    }

    /// Records why a turn in `conversation` could not start.
    pub fn set_start_error(&mut self, conversation: impl Into<String>, error: impl Into<String>) {
        self.start_errors.insert(conversation.into(), error.into());
    }

    /// Forgets the start error for `conversation`.
    pub fn clear_start_error_for(&mut self, conversation: &str) {
        self.start_errors.remove(conversation);
    }

    /// Forgets all start errors.
    pub fn clear_start_error(&mut self) {
        self.start_errors.clear();
    }

    /// Why the last attempt in `conversation` could not start, if any.
    #[must_use]
    pub fn start_error_for(&self, conversation: &str) -> Option<&str> {
        self.start_errors.get(conversation).map(String::as_str)
    }

    /// The failed or stopped turn `conversation` may send again.
    #[must_use]
    pub fn retry_for(&self, conversation: &str) -> Option<&AiLastRequest> {
        if self.is_streaming_conversation(conversation) {
            return None;
        }
        self.last_requests
            .get(conversation)
            .filter(|last| last.retryable)
    }

    /// Marks the turn of `conversation` as unfinished (failed or stopped) so Retry is offered.
    pub fn mark_unfinished(
        &mut self,
        conversation: &str,
        failure: Option<(String, AiFailureKind)>,
        unsupported_tools: bool,
    ) {
        if let Some(last) = self.last_requests.get_mut(conversation) {
            let (failure, kind) = failure.unzip();
            last.failure = failure;
            last.failure_kind = kind;
            last.retryable = true;
            last.unsupported_tools = unsupported_tools;
        }
        // A new failure starts with its raw details folded away.
        self.failure_details_open.remove(conversation);
    }

    /// Whether `conversation` itself has an active streaming request or tool loop.
    #[must_use]
    pub fn is_streaming_conversation(&self, conversation: &str) -> bool {
        self.streams.contains_key(conversation)
    }

    /// Whether any conversation has an active streaming request.
    #[must_use]
    pub fn is_streaming(&self) -> bool {
        !self.streams.is_empty()
    }

    /// The newest request outside this conversation. The displayed target
    /// stays deterministic when more than one thread is working.
    #[must_use]
    pub fn other_active_stream(&self, conversation: &str) -> Option<&AiStreamState> {
        self.streams
            .values()
            .filter(|stream| stream.conversation_id != conversation)
            .max_by_key(|stream| stream.request_id)
    }

    /// Cancels the active stream for `conversation_id`, if any, and clears its
    /// per-session non-high-risk tool allowlist (R3).
    pub fn cancel_conversation(&mut self, conversation_id: &str) -> Option<AiStreamState> {
        self.session_allowed_tools.remove(conversation_id);
        let active = self.streams.remove(conversation_id)?;
        active.request_cancel();
        Some(active)
    }

    /// Cancels every active streaming request across all conversations and clears
    /// all per-session tool allowlists (R1, R3, R4).
    pub fn cancel_active(&mut self) -> Vec<AiStreamState> {
        self.session_allowed_tools.clear();
        let drained: Vec<AiStreamState> = self.streams.drain().map(|(_, s)| s).collect();
        for stream in &drained {
            stream.request_cancel();
        }
        drained
    }

    /// Whether `tool_name` has been granted per-session non-high-risk allow in `conversation_id`.
    #[must_use]
    pub fn is_tool_allowed_in_session(&self, conversation_id: &str, tool_name: &str) -> bool {
        self.session_allowed_tools
            .get(conversation_id)
            .is_some_and(|set| set.contains(tool_name))
    }

    /// Grants per-session non-high-risk allow for `tool_name` in `conversation_id`.
    /// Callers MUST verify the operation is NOT high-risk before calling (R3, R11).
    pub fn allow_tool_in_session(&mut self, conversation_id: &str, tool_name: impl Into<String>) {
        self.session_allowed_tools
            .entry(conversation_id.to_owned())
            .or_default()
            .insert(tool_name.into());
    }

    /// Revokes all per-session non-high-risk tool allowances for `conversation_id`.
    pub fn clear_session_allowed_tools(&mut self, conversation_id: &str) {
        self.session_allowed_tools.remove(conversation_id);
    }

    /// Lists granted non-high-risk tool names for `conversation_id` in sorted order.
    #[must_use]
    pub fn session_allowed_tools_list(&self, conversation_id: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .session_allowed_tools
            .get(conversation_id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Strips any attached Runbook note chips from the active context, saved drafts,
    /// retry records, and turn context cache (R1: disabling Notes stops AI access).
    pub fn strip_note_chips(&mut self) {
        let before = self.context.len();
        strip_notes(&mut self.context);
        if self.context.len() != before {
            self.set_preview_chip(None);
        }
        for draft in self.drafts.values_mut() {
            let b = draft.context.len();
            strip_notes(&mut draft.context);
            if draft.context.len() != b {
                draft.preview_chip = None;
            }
            if let Some((_, snap_ctx)) = draft.edit_snapshot.as_mut() {
                strip_notes(snap_ctx);
            }
        }
        if let Some((_, snap_ctx)) = self.edit_snapshot.as_mut() {
            strip_notes(snap_ctx);
        }
        for last in self.last_requests.values_mut() {
            strip_notes(&mut last.chips);
        }
        for ctx in self.turn_contexts.values_mut() {
            strip_notes(ctx);
        }
        self.turn_contexts.retain(|_, ctx| !ctx.is_empty());
    }

    /// Whether the end of the transcript is within `slack` of where the reader is.
    #[must_use]
    pub fn at_end(&self, slack: Pixels) -> bool {
        let max = self.scroll.max_offset().height;
        if max <= px(0.0) {
            return true;
        }
        max + self.scroll.offset().y <= slack
    }

    /// Re-derives following from the handle's real offset without moving it.
    pub fn sync_follow(&mut self, slack: Pixels) {
        let offset = self.scroll.offset().y;
        if (offset - self.last_scroll_offset).abs() > px(SCROLL_MOVED) {
            self.follow_bottom = self.at_end(slack);
        }
        self.last_scroll_offset = offset;
        if self.follow_bottom {
            self.unread_while_scrolled = false;
        }
    }

    /// Notes a hand scroll that ends at `next` (negative, from the top).
    pub fn note_user_scroll(&mut self, next: Pixels, slack: Pixels) {
        let max = self.scroll.max_offset().height;
        self.last_scroll_offset = next;
        self.follow_bottom = max + next <= slack;
        if self.follow_bottom {
            self.unread_while_scrolled = false;
        }
    }

    /// New text arrived: it is followed down, or marked unseen without moving.
    pub fn new_content(&mut self) -> bool {
        if self.follow_bottom {
            self.scroll.scroll_to_bottom();
            true
        } else {
            self.unread_while_scrolled = true;
            false
        }
    }

    /// The reply streaming into `conversation`, if one is.
    #[must_use]
    pub fn partial_for(&self, conversation: &str) -> Option<&str> {
        self.streams
            .get(conversation)
            .map(|stream| stream.partial.as_str())
    }

    /// Whether the transcript of `conversation` offers the way back to its end.
    #[must_use]
    pub fn way_down(&self, conversation: &str, slack: Pixels) -> Option<bool> {
        let tracked = self.transcript_conversation.as_deref() == Some(conversation);
        let away = tracked && (!self.follow_bottom || !self.at_end(slack));
        away.then_some(self.unread_while_scrolled)
    }

    /// Notes that the transcript of `conversation` is about to be drawn on `mode`.
    /// When the same conversation moves to another surface - the side panel expanded
    /// to full screen or docked back - the reader keeps their place: a reader at the
    /// end stays at the end, and one scrolled up finds the message that was at the top
    /// of the old surface at the top of the new one (R4).
    ///
    /// A scroll to a message is measured against the viewport of the frame before, so
    /// the first frame on the new surface lands near the message and the next one,
    /// measured against the new viewport, puts it exactly at the top. Returns whether
    /// that next frame is still owed: the caller must ask for it rather than leave the
    /// correction to whatever input happens to redraw next.
    #[must_use]
    pub fn keep_place_on_surface(&mut self, conversation: &str, mode: AiSurfaceMode) -> bool {
        let surface = std::mem::discriminant(&mode);
        let previous = self.transcript_surface.replace(surface);
        if let Some(item) = self.place_anchor.take() {
            self.scroll.scroll_to_top_of_item(item);
        }
        if previous.is_none_or(|previous| previous == surface)
            || self.transcript_conversation.as_deref() != Some(conversation)
        {
            return false;
        }
        if self.follow_bottom {
            self.scroll.scroll_to_bottom();
        } else if self.scroll.children_count() > 0 {
            let (item, _) = self.scroll.logical_scroll_top();
            self.scroll.scroll_to_top_of_item(item);
            self.place_anchor = Some(item);
        }
        self.place_anchor.is_some()
    }

    /// Sends the reader back to the end, following again and clearing the mark.
    pub fn jump_to_bottom(&mut self) {
        self.follow_bottom = true;
        self.last_scroll_offset = self.scroll.offset().y;
        self.place_anchor = None;
        self.unread_while_scrolled = false;
        self.scroll.scroll_to_bottom();
    }

    /// Brings the transcript's tracking up to date for `conversation`.
    pub fn sync_transcript(&mut self, conversation: &str, slack: Pixels) {
        if self.transcript_conversation.as_deref() == Some(conversation) {
            self.sync_follow(slack);
            return;
        }
        self.transcript_conversation = Some(conversation.to_owned());
        self.history_question = None;
        self.keyboard_reply = None;
        self.jump_to_bottom();
    }
}

/// Parsed trailing `@query` mention token in the AI prompt composer (R7).
///
/// Only triggers when `@` sits at index 0 or immediately after whitespace so
/// ordinary email addresses (`user@example.com`) and SSH targets
/// (`root@10.0.0.1`) never falsely open the mention menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiMentionToken {
    /// Byte offset of `@` in the composer text.
    pub start: usize,
    /// Search query immediately following `@` (no whitespace, no extra `@`).
    pub query: String,
}

/// Extracts an active trailing `@query` mention token from `text`, if any (R7).
#[must_use]
pub fn parse_ai_mention_token(text: &str) -> Option<AiMentionToken> {
    if text.is_empty() || text.chars().last().is_some_and(char::is_whitespace) {
        return None;
    }
    let token_start = text.rfind(char::is_whitespace).map_or(0, |ws_idx| {
        ws_idx + text[ws_idx..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &text[token_start..];
    let query = token.strip_prefix('@')?;
    if query.contains('@') {
        return None;
    }
    Some(AiMentionToken {
        start: token_start,
        query: query.to_owned(),
    })
}

/// Removes the active `@query` mention token from `text` after a candidate is selected.
#[must_use]
pub fn strip_ai_mention_token(text: &str, token: &AiMentionToken) -> String {
    let prefix = text.get(..token.start).unwrap_or(text);
    prefix.to_owned()
}

/// Allocates a fresh unique `"thread:<uuid>"` identifier without persisting yet (R4).
#[must_use]
pub fn new_draft_thread_id() -> String {
    format!("thread:{}", Uuid::new_v4())
}

/// Filters candidate model identifiers by case-insensitive substring query (R2).
#[must_use]
pub fn filter_model_candidates<'a>(
    models: impl IntoIterator<Item = &'a String>,
    query: &str,
) -> Vec<&'a String> {
    let needle = query.trim().to_lowercase();
    models
        .into_iter()
        .filter(|model| needle.is_empty() || model.to_lowercase().contains(&needle))
        .collect()
}

/// Formats a token count compactly (`850`, `5.9k`, `32.1k`, `1.2M`), prefixing `~` for estimates.
#[must_use]
pub fn format_compact_tokens(total: u64, estimated: bool) -> String {
    let prefix = if estimated { "~" } else { "" };
    if total >= 1_000_000 {
        format!("{prefix}{:.1}M", total as f64 / 1_000_000.0)
    } else if total >= 1_000 {
        format!("{prefix}{:.1}k", total as f64 / 1_000.0)
    } else {
        format!("{prefix}{total}")
    }
}

/// Parses an optional max output limit string (`""` -> `None`, else validated `1..=MAX`) (R2).
pub fn parse_optional_output_limit(raw: &str) -> Result<Option<u32>, AiBookProblem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<u32>()
        .map_err(|_| AiBookProblem::InvalidOutputLimit {
            max: shellune_core::MAX_AI_OUTPUT_LIMIT,
        })?;
    check_ai_output_limit(parsed)?;
    Ok(Some(parsed))
}

/// Rough local token estimate when a provider omits `usage` (clearly labelled as estimate, R2).
#[must_use]
pub fn estimate_tokens(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    if chars == 0 {
        0
    } else {
        chars.saturating_add(3) / 4
    }
}

/// Live context-window budget estimate for the active AI conversation & composer (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiContextBudget {
    /// Estimated total tokens currently occupying the context window.
    pub used_tokens: u64,
    /// Effective context window capacity of the selected model/provider.
    pub window_tokens: u64,
    /// Whole-percent usage (`0..=999`).
    pub percent: u64,
}

impl AiContextBudget {
    /// Warning threshold (`>= 75%` of context window).
    #[must_use]
    pub const fn is_warning(self) -> bool {
        self.percent >= 75
    }

    /// Danger / overflow threshold (`>= 90%` of context window).
    #[must_use]
    pub const fn is_danger(self) -> bool {
        self.percent >= 90
    }
}

/// Context-window percentage that triggers automatic compaction (in-loop & post-turn).
pub const AI_AUTO_COMPACT_TRIGGER_PCT: u64 = 80;
/// Target context-window percentage aimed for after automatic wire compaction.
pub const AI_AUTO_COMPACT_TARGET_PCT: u64 = 55;
/// Maximum recent conversation messages considered for next-turn context estimation
/// (kept aligned with `MAX_HISTORY_TURNS_SENT` in `view/ai.rs`).
const CONTEXT_HISTORY_WINDOW_TURNS: usize = 20;

/// Summary of an automatic in-loop wire compaction pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireCompactReport {
    /// Number of verbose tool result payloads compacted in place.
    pub compacted_tools: usize,
    /// Number of earlier pre-turn history messages folded into a digest pair.
    pub dropped_history: usize,
    /// Estimated token count before compaction.
    pub tokens_before: u64,
    /// Estimated token count after compaction.
    pub tokens_after: u64,
}

/// Estimates the token footprint of one wire [`ChatMessage`], including tool calls and images.
#[must_use]
pub fn estimate_wire_message_tokens(msg: &ChatMessage) -> u64 {
    let mut total = estimate_tokens(&msg.content).saturating_add(4);
    if let Some(thinking) = msg.thinking.as_deref() {
        total = total.saturating_add(estimate_tokens(thinking));
    }
    for call in &msg.tool_calls {
        total = total
            .saturating_add(estimate_tokens(&call.name))
            .saturating_add(estimate_tokens(&call.arguments))
            .saturating_add(8);
    }
    for img in &msg.images {
        total = total.saturating_add(img.estimated_tokens());
    }
    total
}

/// Estimates the total context tokens of an in-flight streaming LLM request.
#[must_use]
pub fn estimate_wire_context_tokens(
    system_prompt: &str,
    wire_messages: &[ChatMessage],
    tool_count: usize,
) -> u64 {
    let mut total = estimate_tokens(system_prompt);
    for msg in wire_messages {
        total = total.saturating_add(estimate_wire_message_tokens(msg));
    }
    total.saturating_add((tool_count as u64).saturating_mul(120))
}

fn truncate_chars_utf8(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}

fn compact_tool_message_body(msg: &mut ChatMessage, preview_chars: usize) -> bool {
    let orig_chars = msg.content.chars().count();
    if orig_chars <= preview_chars.saturating_add(120) {
        return false;
    }
    let head = truncate_chars_utf8(&msg.content, preview_chars).trim_end();
    let tool_label = msg.tool_name.as_deref().unwrap_or("tool");
    msg.content = format!(
        "{head}\n… [compacted earlier {tool_label} output ({orig_chars} chars) to stay within context window]"
    );
    true
}

/// Automatically compacts `wire_messages` in place whenever a streaming LLM request
/// approaches or exceeds [`AI_AUTO_COMPACT_TRIGGER_PCT`] of `window_tokens`.
///
/// Preserves strict protocol invariants across OpenAI, Anthropic, and Gemini:
/// - Every `Assistant(tool_calls)` message keeps all paired `Tool` results intact.
/// - Earlier prior-turn history is folded into a `[User(prefix), Assistant(digest)]` pair.
/// - The current turn's `User` prompt and most recent tool results stay verbatim unless
///   a single tool output alone would overflow the window.
pub fn compact_wire_messages_for_window(
    system_prompt: &str,
    wire_messages: &mut Vec<ChatMessage>,
    tool_count: usize,
    window_tokens: u64,
    observed_tokens: Option<u64>,
    summary_prefix: &str,
) -> Option<WireCompactReport> {
    let cap = window_tokens.max(1);
    let est_before = estimate_wire_context_tokens(system_prompt, wire_messages, tool_count);
    let effective_before = observed_tokens.map_or(est_before, |obs| est_before.max(obs));
    if effective_before.saturating_mul(100) / cap < AI_AUTO_COMPACT_TRIGGER_PCT {
        return None;
    }
    let target_tokens = cap.saturating_mul(AI_AUTO_COMPACT_TARGET_PCT) / 100;
    let mut compacted_tools = 0usize;
    let mut dropped_history = 0usize;

    // Stage 1: Compact older verbose `ChatRole::Tool` bodies while keeping the latest 4 intact.
    let tool_indices: Vec<usize> = wire_messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == shellune_ai::ChatRole::Tool).then_some(i))
        .collect();
    let keep_recent_tools = 4usize;
    let compactable_tool_count = tool_indices.len().saturating_sub(keep_recent_tools);
    for &idx in &tool_indices[..compactable_tool_count] {
        if compact_tool_message_body(&mut wire_messages[idx], 200) {
            compacted_tools += 1;
            if estimate_wire_context_tokens(system_prompt, wire_messages, tool_count)
                <= target_tokens
                && observed_tokens.is_none_or(|obs| obs <= cap)
            {
                break;
            }
        }
    }

    // Stage 2: If still above target, fold prior-turn history before the current turn's User message
    // into a single `[User(prefix), Assistant(digest)]` pair preserving role alternation.
    let current_est = estimate_wire_context_tokens(system_prompt, wire_messages, tool_count);
    if (current_est > target_tokens || (compacted_tools == 0 && effective_before > target_tokens))
        && let Some(current_user_idx) = wire_messages
            .iter()
            .rposition(|m| m.role == shellune_ai::ChatRole::User)
        && current_user_idx >= 2
    {
        let mut digest = String::new();
        for msg in &wire_messages[..current_user_idx] {
            let role = match msg.role {
                shellune_ai::ChatRole::User => "User",
                shellune_ai::ChatRole::Assistant => "Assistant",
                shellune_ai::ChatRole::Tool => "Tool",
                shellune_ai::ChatRole::System => "System",
            };
            let snippet = truncate_chars_utf8(msg.content.trim(), 180).replace('\n', " ");
            if snippet.is_empty() {
                continue;
            }
            if digest.len() + snippet.len() > 2_400 {
                digest.push_str("- … (earlier turns omitted)\n");
                break;
            }
            digest.push_str("- ");
            digest.push_str(role);
            digest.push_str(": ");
            digest.push_str(&snippet);
            digest.push('\n');
        }
        if digest.trim().is_empty() {
            digest = "- Earlier conversation turns compacted to fit context window.".to_owned();
        }
        let tail = wire_messages.split_off(current_user_idx);
        dropped_history = wire_messages.len();
        wire_messages.clear();
        wire_messages.push(ChatMessage::user(summary_prefix));
        wire_messages.push(ChatMessage::assistant(digest.trim_end()));
        wire_messages.extend(tail);
    }

    // Stage 3: If still >= 80% of window (e.g. huge tool outputs within the active turn),
    // compact all but the latest 2 tool results aggressively, and cap any single giant tool
    // payload that alone exceeds 35% of the window.
    if estimate_wire_context_tokens(system_prompt, wire_messages, tool_count).saturating_mul(100)
        / cap
        >= AI_AUTO_COMPACT_TRIGGER_PCT
    {
        let tool_indices: Vec<usize> = wire_messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| (m.role == shellune_ai::ChatRole::Tool).then_some(i))
            .collect();
        let keep_latest = 2usize;
        let older_count = tool_indices.len().saturating_sub(keep_latest);
        for &idx in &tool_indices[..older_count] {
            if compact_tool_message_body(&mut wire_messages[idx], 100) {
                compacted_tools += 1;
            }
        }
        let max_single_tool_chars =
            ((cap.saturating_mul(35) / 100).saturating_mul(3)).max(600) as usize;
        for &idx in &tool_indices[older_count..] {
            if wire_messages[idx].content.chars().count() > max_single_tool_chars
                && compact_tool_message_body(&mut wire_messages[idx], max_single_tool_chars / 2)
            {
                compacted_tools += 1;
            }
        }
    }

    if compacted_tools == 0 && dropped_history == 0 {
        return None;
    }
    let tokens_after = estimate_wire_context_tokens(system_prompt, wire_messages, tool_count);
    Some(WireCompactReport {
        compacted_tools,
        dropped_history,
        tokens_before: effective_before,
        tokens_after,
    })
}

/// Computes live context-window usage from persisted conversation messages that will
/// be sent on the next turn, pending composer text, and attached context chips (R5).
#[must_use]
pub fn ai_context_budget_estimate(
    conv: Option<&AiConversation>,
    prompt_text: &str,
    context: &ActiveContext,
    redact: bool,
    window_tokens: u64,
) -> AiContextBudget {
    let history_tokens: u64 = conv.map_or(0, |c| {
        let start = c
            .messages
            .len()
            .saturating_sub(CONTEXT_HISTORY_WINDOW_TURNS);
        let active_slice = &c.messages[start..];
        let mut total = 0u64;
        for msg in active_slice {
            total = total.saturating_add(estimate_tokens(&msg.content));
        }
        // Only treat a provider-reported `total_units` as a single-request context floor
        // when that turn had no tool calls; multi-round tool turns store the cumulative
        // sum across all rounds, which would otherwise over-report context occupancy.
        if let Some(reported) = active_slice
            .iter()
            .rev()
            .find_map(|m| m.tool_records.is_empty().then_some(m.usage).flatten())
            .map(|u| u.total_units)
        {
            total = total.max(reported);
        }
        total
    });

    let pending_prompt_tokens = estimate_tokens(prompt_text);
    let pending_context_tokens = context.token_count(redact);
    let used_tokens = history_tokens
        .saturating_add(pending_prompt_tokens)
        .saturating_add(pending_context_tokens);
    let cap = window_tokens.max(1);
    let percent = used_tokens.saturating_mul(100) / cap;
    AiContextBudget {
        used_tokens,
        window_tokens: cap,
        percent: percent.min(999),
    }
}

/// Whether `tool_name` belongs to the read-only automatic internal tool set (R3, R5).
#[must_use]
pub fn ai_tool_is_read_only(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "list_hosts"
            | "list_sessions"
            | "read_terminal_output"
            | "read_command_blocks"
            | "search_notes"
            | "get_note"
            | "list_snippets"
            | "sftp_list_dir"
            | "sftp_read_file"
            | "read_monitor_metrics"
            | "list_monitor_processes"
            | "list_monitor_runtime"
    )
}

/// Whether an approval risk assessment mandates explicit per-call human approval
/// and MUST NEVER be bypassed by per-session allow (R3, R11).
#[must_use]
pub fn ai_approval_requires_explicit_gate(risk: &ApprovalRiskAssessment) -> bool {
    risk.level == ApprovalRiskLevel::High
}

/// Whether an AI provider error likely indicates the endpoint/model rejected `tools` (R3).
#[must_use]
pub fn ai_error_looks_like_unsupported_tools(err: &shellune_ai::AiError) -> bool {
    let message = match err {
        shellune_ai::AiError::Provider { status, message }
            if matches!(*status, 0 | 400 | 404 | 422) =>
        {
            message.as_str()
        }
        _ => return false,
    };
    let lower = message.to_ascii_lowercase();
    (lower.contains("tool") || lower.contains("function"))
        && (lower.contains("support")
            || lower.contains("unknown")
            || lower.contains("invalid")
            || lower.contains("unrecognized")
            || lower.contains("not allowed"))
}

/// Formats one AI conversation into clean Markdown suitable for `.md` export or saving as a Note (R4).
#[must_use]
pub fn format_conversation_markdown(title: &str, conv: &AiConversation) -> String {
    let heading = title.trim();
    let heading = if heading.is_empty() {
        "AI Conversation"
    } else {
        heading
    };
    let mut out = format!("# {heading}\n\n");
    for msg in &conv.messages {
        match msg.role {
            AiMessageRole::User => {
                out.push_str("## You\n\n");
                if !msg.context_labels.is_empty() {
                    out.push_str(&format!(
                        "> Attached: {}\n\n",
                        msg.context_labels.join(", ")
                    ));
                }
                if !msg.content.trim().is_empty() {
                    out.push_str(msg.content.trim());
                    out.push_str("\n\n");
                }
            }
            AiMessageRole::Assistant => {
                if let Some(model) = msg.model.as_deref().filter(|m| !m.is_empty()) {
                    out.push_str(&format!("## Assistant (`{model}`)\n\n"));
                } else {
                    out.push_str("## Assistant\n\n");
                }
                if !msg.tool_records.is_empty() {
                    for rec in &msg.tool_records {
                        let target = rec
                            .target
                            .as_deref()
                            .map(|t| format!(" ({t})"))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "- Tool `{}`{target}: **{}**\n",
                            rec.tool_name, rec.status
                        ));
                    }
                    out.push('\n');
                }
                if !msg.content.trim().is_empty() {
                    out.push_str(msg.content.trim());
                    out.push_str("\n\n");
                }
            }
        }
    }
    out.trim_end().to_owned() + "\n"
}

/// Measured after the parent scroll offset is applied. A large blank tail
/// can report a perfect scroll offset even when the final line is off screen.
#[cfg(feature = "ui-capture")]
#[derive(Default)]
pub(crate) struct ChatTail {
    pub text: std::cell::Cell<Option<gpui::Bounds<Pixels>>>,
    pub actions: std::cell::Cell<Option<gpui::Bounds<Pixels>>>,
}

#[cfg(feature = "ui-capture")]
impl ChatTail {
    pub(crate) fn check(
        &self,
        viewport: gpui::Bounds<Pixels>,
        completed: bool,
    ) -> Result<(), String> {
        let text = self
            .text
            .get()
            .ok_or("the last Markdown block has no bounds")?;
        let slack = px(1.);
        if text.size.height <= px(0.)
            || text.bottom() <= viewport.top()
            || text.bottom() > viewport.bottom() + slack
        {
            return Err(format!(
                "reply end outside transcript: {text:?} in {viewport:?}"
            ));
        }
        if completed {
            let buttons = self.actions.get().ok_or("reply actions have no bounds")?;
            if buttons.size.height <= px(0.)
                || buttons.top() + slack < text.bottom()
                || buttons.bottom() > viewport.bottom() + slack
            {
                return Err(format!(
                    "clipped reply actions: {buttons:?} after {text:?} in {viewport:?}"
                ));
            }
        }
        Ok(())
    }
}

/// Static AI conversation states available to the hidden-window capture tool.
#[cfg(feature = "ui-capture")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiCaptureState {
    /// The stored conversation, at its end.
    Conversation,
    /// The stored conversation read from its top while a frozen partial reply sits
    /// at its end, marked as unseen.
    ScrolledUp,
    /// The recorded operations for the last diagnostic reply are expanded.
    Activity,
    /// A static work-in-progress reply, with a follow-up being typed.
    Drafting,
    /// A thread's context budget, without starting a summary.
    Usage,
    /// External tools available to this chat, using static server metadata.
    ExternalMcp,
    /// The stored conversation whose last question failed, offering Retry.
    Failure,
}

#[cfg(feature = "ui-capture")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatOverlay {
    Models,
    Providers,
    AddProvider,
    ProviderCatalog,
    LeaveProvider,
    ProbeFailed,
    Attach,
    Preview,
    PreviewFile,
    Loading,
    Slash,
    Mention,
    MonitorSamples,
    Reply,
    Code,
    Delete,
    Regenerate,
    Question,
    Command,
    File,
    Files,
    Sessions,
}

/// Whether two attached context chips represent the same semantic item (R5).
fn chips_same_identity(a: &ContextChip, b: &ContextChip) -> bool {
    match (a, b) {
        (ContextChip::HostMetadata(x), ContextChip::HostMetadata(y)) => {
            x.name == y.name
                && x.protocol == y.protocol
                && x.address == y.address
                && x.port == y.port
        }
        (ContextChip::Note(x), ContextChip::Note(y)) => {
            x.title == y.title && x.tags == y.tags && x.body == y.body
        }
        (ContextChip::CommandBlock(x), ContextChip::CommandBlock(y)) => {
            x.command == y.command && x.output == y.output && x.exit_code == y.exit_code
        }
        (
            ContextChip::SelectedTerminalText { text: x, .. },
            ContextChip::SelectedTerminalText { text: y, .. },
        ) => x == y,
        (
            ContextChip::RecentTerminalOutput {
                label: lx, text: x, ..
            },
            ContextChip::RecentTerminalOutput {
                label: ly, text: y, ..
            },
        ) => lx == ly && x == y,
        (ContextChip::File(x), ContextChip::File(y)) => {
            x.source == y.source && x.path == y.path && x.session_label == y.session_label
        }
        (ContextChip::Monitor(x), ContextChip::Monitor(y)) => {
            x.session_label == y.session_label
                && x.scope == y.scope
                && x.focus == y.focus
                && x.summary == y.summary
        }
        (ContextChip::Snippet(x), ContextChip::Snippet(y)) => x.name == y.name && x.body == y.body,
        (ContextChip::Image(x), ContextChip::Image(y)) => {
            x.media_type == y.media_type
                && x.byte_len == y.byte_len
                && x.base64_data == y.base64_data
        }
        _ => false,
    }
}

/// Removes every note chip of `context`.
fn strip_notes(context: &mut ExplicitContext) {
    for idx in (0..context.len()).rev() {
        if matches!(context.chips().get(idx), Some(ContextChip::Note(_))) {
            context.remove(idx);
        }
    }
}

/// Result of querying an AI provider's API key from the encrypted `VaultStore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiVaultKeyError {
    /// The Vault is locked and must be unlocked first (R5).
    Locked,
    /// The Vault is currently being opened at startup.
    Opening,
    /// Opening the Vault failed with a readable error.
    Problem(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_mcp::{ApprovalContext, ApprovalOperation, assess_approval_risk_with_context};

    #[test]
    fn filter_model_candidates_matches_case_insensitively_without_truncation() {
        let models: Vec<String> = (0..60).map(|i| format!("gpt-4.1-mini-{i:02}")).collect();
        assert_eq!(filter_model_candidates(&models, "").len(), 60);
        let hits = filter_model_candidates(&models, "MINI-4");
        assert_eq!(hits.len(), 10);
        assert!(hits.iter().all(|m| m.contains("mini-4")));
        assert!(filter_model_candidates(&models, "claude").is_empty());
    }

    #[test]
    fn parse_optional_generation_options_validates_bounds() {
        assert_eq!(parse_optional_output_limit(""), Ok(None));
        assert_eq!(parse_optional_output_limit("8192"), Ok(Some(8192)));
        assert!(parse_optional_output_limit("0").is_err());
        assert!(parse_optional_output_limit("2000000").is_err());
    }

    #[test]
    fn format_compact_tokens_abbreviates_cleanly() {
        assert_eq!(format_compact_tokens(850, false), "850");
        assert_eq!(format_compact_tokens(850, true), "~850");
        assert_eq!(format_compact_tokens(5_900, false), "5.9k");
        assert_eq!(format_compact_tokens(32_078, false), "32.1k");
        assert_eq!(format_compact_tokens(1_250_000, true), "~1.2M");
    }

    #[test]
    fn read_only_vs_write_and_high_risk_tui_gate_invariants() {
        assert!(ai_tool_is_read_only("read_terminal_output"));
        assert!(ai_tool_is_read_only("sftp_read_file"));
        assert!(!ai_tool_is_read_only("execute_terminal_command"));
        assert!(!ai_tool_is_read_only("sftp_write_file"));
        assert!(!ai_tool_is_read_only("connect_host"));

        let safe_op = ApprovalOperation::ExecuteTerminalCommand {
            session_id: "s1".to_owned(),
            session_label: "prod".to_owned(),
            command: "systemctl status nginx".to_owned(),
        };
        let safe_risk = assess_approval_risk_with_context(&safe_op, ApprovalContext::default());
        assert!(!ai_approval_requires_explicit_gate(&safe_risk));

        // Alternate-screen TUI mode MUST trigger high-risk explicit gate.
        let tui_risk = assess_approval_risk_with_context(
            &safe_op,
            ApprovalContext {
                is_alternate_screen: true,
            },
        );
        assert!(ai_approval_requires_explicit_gate(&tui_risk));

        // Destructive commands MUST trigger high-risk explicit gate.
        let danger_op = ApprovalOperation::ExecuteTerminalCommand {
            session_id: "s1".to_owned(),
            session_label: "prod".to_owned(),
            command: "rm -rf /var/log/app".to_owned(),
        };
        let danger_risk = assess_approval_risk_with_context(&danger_op, ApprovalContext::default());
        assert!(ai_approval_requires_explicit_gate(&danger_risk));
    }

    #[test]
    fn thinking_disclosure_toggle_works_during_thinking_only_phase() {
        let provider = AiProviderConfig::new(
            "Test",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1",
            "o3-mini",
            false,
            false,
        )
        .expect("provider");
        let mut stream = AiStreamState::new(
            1,
            Arc::new(AtomicBool::new(false)),
            "conv-1".to_owned(),
            "global".to_owned(),
            None,
            provider,
            "o3-mini".to_owned(),
            None,
            false,
            String::new(),
            Vec::new(),
        );
        stream.thinking.push_str("Analyzing root cause...");
        assert!(
            stream.is_thinking_expanded(),
            "auto-expands in thinking-only phase"
        );
        stream.toggle_thinking_expanded();
        assert!(
            !stream.is_thinking_expanded(),
            "user can collapse during thinking-only phase"
        );
        stream.toggle_thinking_expanded();
        assert!(stream.is_thinking_expanded(), "user can re-expand");
    }

    #[test]
    fn format_conversation_markdown_includes_model_and_redacted_tools() {
        let conv = AiConversation {
            id: "thread:1".to_owned(),
            scope: Some("global".to_owned()),
            title: Some("Nginx Triage".to_owned()),
            provider_id: None,
            model: Some("gpt-4.1".to_owned()),
            assistant_mode: Some(true),
            next_message_id: 2,
            updated_unix: 100,
            messages: vec![
                AiHistoryMessage::user("Why is nginx failing?", 100).with_id(0),
                AiHistoryMessage::assistant("Port 80 is in use.", 101, false)
                    .with_id(1)
                    .with_model("gpt-4.1")
                    .with_tool_records(vec![AiStoredToolRecord {
                        tool_name: "read_terminal_output".to_owned(),
                        target: Some("prod-web".to_owned()),
                        status: "ok".to_owned(),
                        input_summary: None,
                        result_summary: None,
                        redacted: true,
                        duration_ms: Some(12),
                    }]),
            ],
        };
        let md = format_conversation_markdown("Nginx Triage", &conv);
        assert!(md.contains("# Nginx Triage"));
        assert!(md.contains("## Assistant (`gpt-4.1`)"));
        assert!(md.contains("Tool `read_terminal_output` (prod-web): **ok**"));
        assert!(md.contains("Port 80 is in use."));
    }

    #[test]
    fn surface_mode_suppresses_duplicate_thread_controls_when_fullscreen_sidebar_visible() {
        let initial = AiPanelState::default();
        let wide_open = AiSurfaceMode::Fullscreen {
            sidebar_visible: initial.sidebar_open,
            narrow: false,
        };
        assert!(wide_open.fills_height());
        assert!(wide_open.is_fullscreen());
        assert!(wide_open.sidebar_visible());
        assert!(!wide_open.shows_inline_thread_switcher());

        let wide_collapsed = AiSurfaceMode::Fullscreen {
            sidebar_visible: false,
            narrow: false,
        };
        assert!(wide_collapsed.fills_height());
        assert!(wide_collapsed.is_fullscreen());
        assert!(!wide_collapsed.sidebar_visible());
        assert!(wide_collapsed.shows_inline_thread_switcher());

        let narrow = AiSurfaceMode::Fullscreen {
            sidebar_visible: initial.sidebar_drawer_open,
            narrow: true,
        };
        assert!(narrow.is_fullscreen());
        assert!(narrow.shows_inline_thread_switcher());

        assert!(AiSurfaceMode::SidePanel.fills_height());
        assert!(!AiSurfaceMode::SidePanel.is_fullscreen());
        assert!(AiSurfaceMode::SidePanel.shows_inline_thread_switcher());

        assert!(!AiSurfaceMode::Modal.fills_height());
        assert!(!AiSurfaceMode::Modal.is_fullscreen());
        assert!(AiSurfaceMode::Modal.shows_inline_thread_switcher());
    }

    #[test]
    fn parse_ai_mention_token_triggers_at_line_start_or_after_whitespace_and_ignores_emails() {
        // Line start
        let at = parse_ai_mention_token("@").expect("bare @");
        assert_eq!(at.start, 0);
        assert_eq!(at.query, "");
        assert_eq!(strip_ai_mention_token("@", &at), "");

        let query = parse_ai_mention_token("@prod-web").expect("@query");
        assert_eq!(query.start, 0);
        assert_eq!(query.query, "prod-web");
        assert_eq!(strip_ai_mention_token("@prod-web", &query), "");

        // After space / newline / tab / full-width CJK space
        let after_space = parse_ai_mention_token("compare @db").expect("after space");
        assert_eq!(after_space.start, 8);
        assert_eq!(after_space.query, "db");
        assert_eq!(
            strip_ai_mention_token("compare @db", &after_space),
            "compare "
        );

        let after_newline = parse_ai_mention_token("first line\n@nginx").expect("after newline");
        assert_eq!(after_newline.start, 11);
        assert_eq!(after_newline.query, "nginx");
        assert_eq!(
            strip_ai_mention_token("first line\n@nginx", &after_newline),
            "first line\n"
        );

        let after_cjk_space = parse_ai_mention_token("查看\u{3000}@日志").expect("after CJK space");
        assert_eq!(after_cjk_space.query, "日志");
        assert_eq!(
            strip_ai_mention_token("查看\u{3000}@日志", &after_cjk_space),
            "查看\u{3000}"
        );

        // Emails, SSH targets, trailing space, slash commands, double @ must NOT trigger
        assert_eq!(parse_ai_mention_token(""), None);
        assert_eq!(parse_ai_mention_token("user@example.com"), None);
        assert_eq!(parse_ai_mention_token("contact ops@example.com"), None);
        assert_eq!(parse_ai_mention_token("ssh root@10.0.0.1"), None);
        assert_eq!(parse_ai_mention_token("@prod "), None);
        assert_eq!(parse_ai_mention_token("@@double"), None);
        assert_eq!(parse_ai_mention_token("@a@b"), None);
        assert_eq!(parse_ai_mention_token("/explain"), None);
    }

    #[test]
    fn t7_context_budget_monitor_tools_plan_cancel_and_chip_dedup() {
        // 1. All 3 monitor tools are strictly read-only.
        for tool in [
            "read_monitor_metrics",
            "list_monitor_processes",
            "list_monitor_runtime",
        ] {
            assert!(ai_tool_is_read_only(tool), "{tool} must be read-only");
        }

        // 2. Live context budget updates cleanly as prompt/chips change and triggers warning/danger.
        let mut ctx = ActiveContext::default();
        let empty_budget = ai_context_budget_estimate(None, "", &ctx, true, 1_000);
        assert_eq!(empty_budget.used_tokens, 0);
        assert!(!empty_budget.is_warning());

        let file_chip = ContextChip::File(
            shellune_ai::FileContext::from_text(
                "/etc/nginx/nginx.conf",
                shellune_ai::FileContextSource::Sftp,
                Some("web".to_owned()),
                &"worker_processes auto;\n".repeat(140),
                None,
                false,
            )
            .expect("file chip"),
        );
        ctx.push(file_chip.clone());
        let with_chip = ai_context_budget_estimate(None, "diagnose 502", &ctx, true, 1_000);
        assert!(with_chip.used_tokens > 750, "got {}", with_chip.used_tokens);
        assert!(with_chip.is_warning());

        // Removing the chip lowers the budget immediately.
        ctx.remove(0);
        let after_remove = ai_context_budget_estimate(None, "diagnose 502", &ctx, true, 1_000);
        assert!(after_remove.used_tokens < with_chip.used_tokens);

        // 3. Deduplication works for File, Monitor, and Snippet chips.
        let mut panel = AiPanelState::new();
        assert!(panel.push_context_chip_dedup(file_chip.clone()));
        assert!(!panel.push_context_chip_dedup(file_chip));

        let monitor_chip = ContextChip::Monitor(shellune_ai::MonitorContext {
            session_label: "web".to_owned(),
            scope: shellune_ai::MonitorContextKind::Overview,
            focus: None,
            captured_at_ms: Some(1_000),
            summary: "CPU: 45%".to_owned(),
            unredacted: false,
        });
        assert!(panel.push_context_chip_dedup(monitor_chip.clone()));
        assert!(!panel.push_context_chip_dedup(monitor_chip));

        let snippet_chip = ContextChip::Snippet(shellune_ai::SnippetContext {
            name: "Check nginx".to_owned(),
            folder: None,
            tags: Vec::new(),
            body: "nginx -t".to_owned(),
        });
        assert!(panel.push_context_chip_dedup(snippet_chip.clone()));
        assert!(!panel.push_context_chip_dedup(snippet_chip));

        // 4. Multi-step plan records calls and Cancel Remaining skips pending while preserving completed.
        let provider = AiProviderConfig::new(
            "Test",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1",
            "gpt-4.1",
            false,
            false,
        )
        .expect("provider");
        let mut stream = AiStreamState::new(
            1,
            Arc::new(AtomicBool::new(false)),
            "conv-plan".to_owned(),
            "global".to_owned(),
            None,
            provider,
            "gpt-4.1".to_owned(),
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let c1 = AiToolCall::new("c1", "read_monitor_metrics", r#"{"session_id":"s1"}"#);
        let c2 = AiToolCall::new("c2", "list_monitor_processes", r#"{"session_id":"s1"}"#);
        let c3 = AiToolCall::new("c3", "execute_terminal_command", r#"{"command":"ls"}"#);
        stream.record_plan_calls(&[c1.clone(), c2.clone(), c3.clone()]);
        stream.pending_calls.push_back(c2);
        stream.pending_calls.push_back(c3);
        stream.set_plan_step_status("c1", AiPlanStepStatus::Completed, Some("ok".to_owned()));
        let drained = stream.cancel_remaining_plan_steps();
        assert_eq!(drained.len(), 2);
        let plan = stream.plan.expect("plan");
        assert!(plan.cancelled_remaining);
        assert_eq!(plan.steps[0].status, AiPlanStepStatus::Completed);
        assert_eq!(plan.steps[1].status, AiPlanStepStatus::Skipped);
        assert_eq!(plan.steps[2].status, AiPlanStepStatus::Skipped);
    }

    #[test]
    fn auto_wire_compaction_shrinks_overflowing_tool_loops_and_avoids_cumulative_usage_inflation() {
        // 1. Multi-round tool calls track cumulative billed usage separately from single-round
        //    context occupancy so a 10-round turn never inflates the next-turn context meter.
        let provider = AiProviderConfig::new(
            "Test",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1",
            "gpt-5",
            false,
            false,
        )
        .expect("provider");
        let mut stream = AiStreamState::new(
            1,
            Arc::new(AtomicBool::new(false)),
            "conv-usage".to_owned(),
            "global".to_owned(),
            None,
            provider,
            "gpt-5".to_owned(),
            None,
            true,
            String::new(),
            Vec::new(),
        );
        for round in 0..10u64 {
            stream.add_usage(AiTokenUsage {
                input_tokens: 35_000 + round * 1_000,
                output_tokens: 500,
                total_tokens: 35_500 + round * 1_000,
            });
        }
        assert_eq!(
            stream.accumulated_usage.expect("accumulated").total_tokens,
            400_000
        );
        assert_eq!(
            stream.last_round_usage.expect("last round").total_tokens,
            44_500
        );

        let mut conv = AiConversation {
            id: "conv-usage".to_owned(),
            scope: Some("global".to_owned()),
            title: None,
            provider_id: None,
            model: None,
            assistant_mode: None,
            next_message_id: 2,
            updated_unix: 100,
            messages: Vec::new(),
        };
        conv.messages.push(shellune_storage::AiHistoryMessage::user(
            "Check agents",
            100,
        ));
        conv.messages.push(
            shellune_storage::AiHistoryMessage::assistant("All checked.", 101, false)
                .with_tool_records(vec![shellune_storage::AiStoredToolRecord {
                    tool_name: "read_terminal_output".to_owned(),
                    target: Some("tencent-cn".to_owned()),
                    status: "ok".to_owned(),
                    input_summary: None,
                    result_summary: Some("ok".to_owned()),
                    redacted: false,
                    duration_ms: Some(0),
                }])
                .with_usage(shellune_storage::AiStoredUsage {
                    input_units: 395_000,
                    output_units: 5_000,
                    total_units: 400_000,
                }),
        );
        let budget =
            ai_context_budget_estimate(Some(&conv), "", &ActiveContext::default(), true, 400_000);
        assert!(
            budget.percent < 10,
            "multi-round cumulative billed usage must not inflate next-turn context budget: {budget:?}"
        );

        // 2. Automatic wire compaction shrinks verbose older tool outputs and folds prior history
        //    while keeping every tool_call_id paired and the latest 4 tool outputs intact.
        let mut wire = vec![
            ChatMessage::user("Old question 1 ".repeat(60)),
            ChatMessage::assistant("Old answer 1 ".repeat(60)),
            ChatMessage::user("Old question 2 ".repeat(60)),
            ChatMessage::assistant("Old answer 2 ".repeat(60)),
            ChatMessage::user("Current troubleshooting request"),
        ];
        for i in 0..6 {
            let call_id = format!("call_{i}");
            wire.push(ChatMessage::assistant_with_tool_calls(
                String::new(),
                vec![AiToolCall::new(&call_id, "read_terminal_output", "{}")],
            ));
            wire.push(ChatMessage::tool_result(
                &call_id,
                Some("read_terminal_output".to_owned()),
                format!("LINE-{i}: {}", "x".repeat(2_000)),
                false,
            ));
        }
        let report = compact_wire_messages_for_window(
            "You are a terminal assistant.",
            &mut wire,
            4,
            4_500,
            None,
            "Compacted conversation summary (earlier turns):",
        )
        .expect("compaction should trigger above 80% of window");
        assert!(report.compacted_tools >= 2, "{report:?}");
        assert!(report.dropped_history >= 4, "{report:?}");
        assert!(
            report.tokens_after < report.tokens_before,
            "compaction must reduce wire token footprint: {report:?}"
        );
        // Every tool call remains paired with its tool_result.
        let tool_ids: Vec<&str> = wire
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        assert_eq!(
            tool_ids,
            vec!["call_0", "call_1", "call_2", "call_3", "call_4", "call_5"]
        );
        // Prior-turn history begins with User followed by Assistant digest.
        assert_eq!(wire[0].role, shellune_ai::ChatRole::User);
        assert_eq!(wire[1].role, shellune_ai::ChatRole::Assistant);
        assert_eq!(wire[2].role, shellune_ai::ChatRole::User);
    }
}
