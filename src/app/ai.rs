//! Built-in AI Assistant state: provider library, device-local conversation
//! history, explicit context chips, streaming cancellation, and provider editor
//! state (R1, R5, R6, R9, R11).
//!
//! Deliberately contains zero external MCP Client state or configuration (R9).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui::{Entity, FocusHandle, Pixels, ScrollHandle, px};

use shellune_ai::{ContextChip, ExplicitContext};
use shellune_core::{
    AiProtocol, AiProviderBook, AiProviderConfig, AiProviderId, AiProviderProblem, MdBlock,
    SessionId, parse_markdown,
};
use shellune_storage::{
    AiConversation, AiHistoryBook, AiHistoryMessage, AiHistoryStore, AiProviderStore,
};

use crate::app::copy::{self, Locale};
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;

/// Why an AI provider configuration save was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiProviderSaveError {
    /// Field validation failed (blank name, invalid URL, unconfirmed non-loopback HTTP, etc.).
    Problem(AiProviderProblem),
    /// Atomic persistence failed or an unreadable file was protected from overwrite.
    Write(String),
}

impl AiProviderSaveError {
    /// Localized explanation for Settings inline errors and toasts.
    #[must_use]
    pub fn text(&self, locale: Locale) -> String {
        match self {
            Self::Problem(problem) => copy::ai_provider_problem_text(problem, locale),
            Self::Write(reason) => {
                let strings = copy::ai_for(locale);
                copy::fill(strings.save_failed, &[("reason", reason)])
            }
        }
    }
}

/// Syncable non-secret AI provider configurations (`ai_providers.json`).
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

/// Device-local AI conversation history (`ai_history.json`, excluded from sync — R5, R11).
#[derive(Clone, Debug)]
pub struct AiHistoryLibrary {
    store: AiHistoryStore,
    book: AiHistoryBook,
    read_problem: Option<String>,
    write_problem: Option<String>,
}

impl AiHistoryLibrary {
    /// Loads `ai_history.json` strictly without overwriting unreadable files.
    #[must_use]
    pub fn load(store: AiHistoryStore) -> Self {
        match store.load() {
            Ok(book) => Self {
                store,
                book,
                read_problem: None,
                write_problem: None,
            },
            Err(error) => Self {
                read_problem: Some(error.to_string()),
                store,
                book: AiHistoryBook::new(),
                write_problem: None,
            },
        }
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

    /// Creates a new empty conversation thread in `scope` and persists locally (R4).
    pub fn create_thread(&mut self, scope: impl Into<String>, now_unix: u64) -> String {
        let mut next = self.book.clone();
        let id = next.create_thread(scope, now_unix);
        self.commit(next);
        id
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

    /// Truncates messages in `conversation_id` from `index` onward (Edit & Resend / Regenerate, R4).
    pub fn truncate_from(&mut self, conversation_id: &str, index: usize) -> bool {
        let mut next = self.book.clone();
        if !next.truncate_from(conversation_id, index) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Pops a trailing cancelled assistant stub from `conversation_id`, if present (R4).
    pub fn pop_trailing_cancelled_assistant(&mut self, conversation_id: &str) -> bool {
        let mut next = self.book.clone();
        if !next.pop_trailing_cancelled_assistant(conversation_id) {
            return false;
        }
        self.commit(next);
        true
    }

    /// Whether no local history is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.book.is_empty()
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

    /// Ensures the final turn in `conversation_id` is `message` without duplicating
    /// on Retry or Regenerate, and persists locally (R4).
    pub fn ensure_last_user_turn(
        &mut self,
        conversation_id: impl Into<String>,
        scope: Option<String>,
        provider_id: Option<AiProviderId>,
        message: AiHistoryMessage,
    ) {
        let mut next = self.book.clone();
        next.ensure_last_user_turn(conversation_id, scope, provider_id, message);
        self.commit(next);
    }

    /// Clears one conversation by id.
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
        if self.read_problem.is_some() {
            // Never overwrite a corrupt or newer file on disk.
            return;
        }
        match self.store.save(&next) {
            Ok(()) => {
                self.book = next;
                self.write_problem = None;
            }
            Err(error) => {
                self.write_problem = Some(error.to_string());
            }
        }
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

/// Editor form state for adding or editing an AI provider in Settings (R5).
/// Non-secret values an AI provider editor started with. The typed key is never
/// included: dirty tracking only asks whether a new secret was entered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderOriginal {
    pub name: String,
    pub protocol: AiProtocol,
    pub base_url: String,
    pub model: String,
    pub clear_api_key: bool,
    pub allow_insecure_http: bool,
}

pub struct AiProviderEditor {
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
    /// Model identifier field.
    pub model: Entity<TextField>,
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
    /// Inline persistence error, or a validation error with no single field.
    pub problem: Option<String>,
    /// Transient connection test result or running probe handle (never affects `is_dirty`).
    pub test_state: Option<AiConnectionTestState>,
    /// Transient model-discovery result or running fetch handle (never affects `is_dirty`).
    pub models_state: Option<AiModelsFetchState>,
}

impl AiProviderEditor {
    /// Whether this opening differs from its non-secret baseline or holds a new key.
    pub fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.name.read(cx).text() != self.original.name
            || self.protocol != self.original.protocol
            || self.base_url.read(cx).text() != self.original.base_url
            || self.model.read(cx).text() != self.original.model
            || self.clear_api_key != self.original.clear_api_key
            || self.allow_insecure_http != self.original.allow_insecure_http
            || !self.api_key.read(cx).text().is_empty()
    }

    /// Cancels any running connection test probe or model discovery request immediately.
    pub fn cancel_test(&mut self) {
        if let Some(AiConnectionTestState::Running { cancel, .. }) = self.test_state.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(AiModelsFetchState::Running { cancel, .. }) = self.models_state.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Active streaming AI request state (R1, R4, R5).
pub struct AiStreamState {
    /// Monotonic request identifier to ignore stale events after cancellation.
    pub request_id: u64,
    /// Cooperative cancellation flag shared with the background SSE reader.
    pub cancel: Arc<AtomicBool>,
    /// Conversation thread key receiving the response.
    pub conversation_id: String,
    /// Scope key (`"global"`, `"host:<uuid>"`, or `"session:<uuid>"`) owning this thread.
    pub scope: String,
    /// Active session id where this stream was started, if any (for Jump to active chat).
    pub session_id: Option<SessionId>,
    /// Provider used for this turn.
    pub provider_id: AiProviderId,
    /// Accumulated assistant text received so far.
    pub partial: String,
    /// Accumulated reasoning/thinking text received so far, if the model emits it.
    pub thinking: String,
    /// Whether the live streaming thought process disclosure is expanded.
    pub thinking_expanded: bool,
    /// Cached parsed Markdown AST for `partial`, invalidated only when `partial.len()` grows.
    cached_markdown: RefCell<(usize, Rc<Vec<MdBlock>>)>,
    /// Last time a streaming delta triggered a full UI repaint (for frame pacing).
    pub last_paint: Option<Instant>,
    /// Whether a throttled flush timer is already scheduled to paint buffered deltas.
    pub paint_scheduled: bool,
}

impl AiStreamState {
    /// Creates a fresh streaming state with an empty partial buffer and AST cache.
    #[must_use]
    pub fn new(
        request_id: u64,
        cancel: Arc<AtomicBool>,
        conversation_id: String,
        scope: String,
        session_id: Option<SessionId>,
        provider_id: AiProviderId,
    ) -> Self {
        Self {
            request_id,
            cancel,
            conversation_id,
            scope,
            session_id,
            provider_id,
            partial: String::new(),
            thinking: String::new(),
            thinking_expanded: false,
            cached_markdown: RefCell::new((0, Rc::new(Vec::new()))),
            last_paint: None,
            paint_scheduled: false,
        }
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
}

/// The last turn sent from the panel, kept so a failed or stopped turn can be sent
/// again as it was, into the conversation that asked it (ADR-4, R2).
#[derive(Clone, Debug, Default)]
pub struct AiLastRequest {
    /// The conversation the turn was asked in; only that conversation offers Retry.
    pub conversation_id: String,
    /// The words of the prompt, trimmed.
    pub prompt: String,
    /// The context chips that went with it.
    pub chips: ExplicitContext,
    /// Why the turn failed (secret-redacted); `None` while it is running, after it
    /// went through, or when it was stopped.
    pub failure: Option<String>,
}

/// The least change of the transcript offset that counts as the reader scrolling,
/// in pixels; anything smaller is layout rounding.
const SCROLL_MOVED: f32 = 0.5;

/// Interactive state of the Built-in AI Assistant panel (R4, R5, R6).
pub struct AiPanelState {
    /// User-selected provider override (falls back to default provider when `None`).
    pub selected_provider: Option<AiProviderId>,
    /// Active conversation thread id per scope (`"global"`, `"host:<uuid>"`, `"session:<uuid>"`, R4).
    pub active_threads: HashMap<String, String>,
    /// Inline rename editor for a thread `(thread_id, input_field)` (R4).
    pub renaming_thread: Option<(String, Entity<TextField>)>,
    /// Thread id awaiting inline delete confirmation (R4).
    pub pending_delete_thread: Option<String>,
    /// Whether Settings "Clear all local history" is awaiting inline confirmation (R4).
    pub pending_clear_all: bool,
    /// User message being edited for Edit & Resend: `(conversation_id, message_index)` (R4).
    pub editing_turn: Option<(String, usize)>,
    /// Explicitly attached context chips (empty by default — R6).
    pub context: ExplicitContext,
    /// Index of the attached context chip whose inline preview card is currently expanded (R5).
    pub preview_chip: Option<usize>,
    /// Highlighted row inside the `/` slash command popover (R4).
    pub slash_highlight: usize,
    /// Composer text for which the user explicitly dismissed the `/` slash menu with Escape.
    pub slash_dismissed_text: Option<String>,
    /// Last observed non-empty state of `prompt`, so typing normal text does not trigger
    /// full-window re-renders on every keystroke.
    pub prompt_has_text: bool,
    /// Last observed `/` slash-command active state of `prompt`.
    pub prompt_slash_active: bool,
    /// Multi-line prompt composer (lazily created with GPUI context).
    pub prompt: Option<Entity<TextArea>>,
    /// In-flight streaming request, if any.
    pub stream: Option<AiStreamState>,
    /// Monotonic counter for stream request ids.
    pub next_request_id: u64,
    /// Why the last attempt to send could not start (no provider, a locked Vault);
    /// shown only in `error_conversation`. A turn's own failure lives on
    /// [`AiLastRequest::failure`].
    pub error: Option<String>,
    /// The conversation `error` was raised in.
    pub error_conversation: Option<String>,
    /// The last turn sent, for "Retry".
    pub last_request: Option<AiLastRequest>,
    /// Whether the last turn failed or was stopped, so it can be sent again.
    pub retryable: bool,
    /// Whether "Clear chat" is waiting for its inline confirmation.
    pub pending_clear: bool,
    /// Whether the transcript follows new text down; a scroll up away from the end
    /// stops it until the reader comes back to the end or sends again.
    pub follow_bottom: bool,
    /// Whether text arrived while the reader was away from the end: the transcript
    /// says so and offers the way back down without moving what is being read.
    pub unread_while_scrolled: bool,
    /// The conversation the two marks above describe. A switch starts the transcript
    /// clean instead of carrying an old conversation's unread mark (R2, R8).
    pub transcript_conversation: Option<String>,
    /// Scroll handle for the conversation transcript.
    pub scroll: ScrollHandle,
    /// Keyboard focus of the transcript, reached from the composer by Shift+Tab so
    /// Home/End/Page keys scroll it; a click does not take it (R1, R2).
    pub transcript_focus: Option<FocusHandle>,
    /// Last offset observed while deciding whether the reader follows the end.
    /// A layout-only height change leaves this unchanged and must not look like a scroll.
    pub last_scroll_offset: Pixels,
    /// The reply the keyboard is on while the transcript has the keys: ↑/↓ move it
    /// between replies and Enter opens its actions. `None` means the last reply.
    /// Kept with the conversation it was chosen in, so another conversation, or this
    /// one cleared and written again, starts on its last reply.
    pub keyboard_reply: Option<(String, usize)>,
    /// Whether the transcript had the keyboard when the window was last drawn, so
    /// the reply the keys are on is marked only while they really are there.
    pub transcript_has_keys: bool,
    /// In-memory attached context chips per `(conversation_id, user_message_index)`
    /// so follow-up turns, Regenerate, and Edit & Resend preserve attached context
    /// without bloating `ai_history.json` on disk.
    pub turn_contexts: HashMap<(String, usize), ExplicitContext>,
    /// In-memory reasoning/thinking text per `(conversation_id, assistant_message_index)`
    /// so completed replies keep a collapsible "Thought process" disclosure without
    /// polluting saved history, copied answers, or saved notes.
    pub turn_thinking: HashMap<(String, usize), String>,
    /// Expanded state of completed replies' thought process disclosures.
    pub thinking_expanded: HashMap<(String, usize), bool>,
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
            selected_provider: None,
            active_threads: HashMap::new(),
            renaming_thread: None,
            pending_delete_thread: None,
            pending_clear_all: false,
            editing_turn: None,
            context: ExplicitContext::new(),
            preview_chip: None,
            slash_highlight: 0,
            slash_dismissed_text: None,
            prompt_has_text: false,
            prompt_slash_active: false,
            prompt: None,
            stream: None,
            next_request_id: 1,
            error: None,
            error_conversation: None,
            last_request: None,
            retryable: false,
            pending_clear: false,
            follow_bottom: true,
            unread_while_scrolled: false,
            transcript_conversation: None,
            scroll: ScrollHandle::new(),
            transcript_focus: None,
            last_scroll_offset: px(0.0),
            keyboard_reply: None,
            transcript_has_keys: false,
            turn_contexts: HashMap::new(),
            turn_thinking: HashMap::new(),
            thinking_expanded: HashMap::new(),
        }
    }

    /// Removes cached per-turn contexts and thinking disclosures for `conversation_id`
    /// starting at `from_index` (inclusive).
    pub fn prune_turn_metadata(&mut self, conversation_id: &str, from_index: usize) {
        self.turn_contexts
            .retain(|(conv, idx), _| conv != conversation_id || *idx < from_index);
        self.turn_thinking
            .retain(|(conv, idx), _| conv != conversation_id || *idx < from_index);
        self.thinking_expanded
            .retain(|(conv, idx), _| conv != conversation_id || *idx < from_index);
    }

    /// Attaches `chip` only if no semantically identical chip is already attached (R5).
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
        true
    }

    /// Removes the chip at `index`, keeping `preview_chip` in bounds (R5).
    pub fn remove_context_chip(&mut self, index: usize) -> bool {
        if self.context.remove(index).is_none() {
            return false;
        }
        if let Some(preview) = self.preview_chip {
            if preview == index {
                self.preview_chip = None;
            } else if preview > index {
                self.preview_chip = Some(preview - 1);
            }
        }
        true
    }

    /// Records why a turn in `conversation` could not start.
    pub fn set_start_error(&mut self, conversation: impl Into<String>, error: impl Into<String>) {
        self.error = Some(error.into());
        self.error_conversation = Some(conversation.into());
    }

    /// Forgets why the last attempt could not start.
    pub fn clear_start_error(&mut self) {
        self.error = None;
        self.error_conversation = None;
    }

    /// Why the last attempt in `conversation` could not start, if it is the one
    /// that could not. Another conversation's reason is not shown here (R2).
    #[must_use]
    pub fn start_error_for(&self, conversation: &str) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|_| self.error_conversation.as_deref() == Some(conversation))
    }

    /// The failed or stopped turn `conversation` may send again. A turn asked in
    /// another conversation is never offered here, so Retry cannot write one
    /// conversation's question into another's history (R2).
    #[must_use]
    pub fn retry_for(&self, conversation: &str) -> Option<&AiLastRequest> {
        if !self.retryable || self.is_streaming() {
            return None;
        }
        self.last_request
            .as_ref()
            .filter(|last| last.conversation_id == conversation)
    }

    /// The turn of `conversation` ended without its reply: it failed for `failure`,
    /// or was stopped when `failure` is `None`. It stays there for Retry.
    pub fn mark_unfinished(&mut self, conversation: &str, failure: Option<String>) {
        if let Some(last) = self
            .last_request
            .as_mut()
            .filter(|last| last.conversation_id == conversation)
        {
            last.failure = failure;
            self.retryable = true;
        }
    }

    /// Whether a reply is streaming into a conversation other than `conversation`;
    /// its Stop and its state belong there, and this one waits to send (R2).
    #[must_use]
    pub fn streaming_elsewhere(&self, conversation: &str) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|stream| stream.conversation_id != conversation)
    }

    /// Cancels any active streaming request immediately (R1, R5).
    pub fn cancel_active(&mut self) -> Option<AiStreamState> {
        let active = self.stream.take()?;
        active.request_cancel();
        Some(active)
    }

    /// Whether a request is currently streaming.
    #[must_use]
    pub fn is_streaming(&self) -> bool {
        self.stream.is_some()
    }

    /// Strips any attached Runbook note chips from the pending explicit context and
    /// from the turn kept for "Retry" (R1: disabling Notes stops AI access).
    pub fn strip_note_chips(&mut self) {
        let before = self.context.len();
        strip_notes(&mut self.context);
        if self.context.len() != before {
            self.preview_chip = None;
        }
        if let Some(last) = self.last_request.as_mut() {
            strip_notes(&mut last.chips);
        }
        for ctx in self.turn_contexts.values_mut() {
            strip_notes(ctx);
        }
        self.turn_contexts.retain(|_, ctx| !ctx.is_empty());
    }

    /// Whether the end of the transcript is within `slack` of where the reader is,
    /// read from the scroll handle so wheel, keyboard and drag scrolling all count.
    #[must_use]
    pub fn at_end(&self, slack: Pixels) -> bool {
        let max = self.scroll.max_offset().height;
        if max <= px(0.0) {
            return true;
        }
        // The offset runs from zero at the top to `-max` at the end.
        max + self.scroll.offset().y <= slack
    }

    /// Re-derives following from the handle's real offset without moving it.
    ///
    /// Only a real offset change counts as the reader's scroll. The viewport can
    /// shrink while the reader stays at the end (an input grows, a chip appears, the
    /// window resizes); a layout change moves `max_offset` without moving `offset`,
    /// and must not silently stop following the stream (R2).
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

    /// Notes a hand scroll that ends at `next` (negative, from the top) and follows
    /// the reader to whatever they can now see.
    pub fn note_user_scroll(&mut self, next: Pixels, slack: Pixels) {
        let max = self.scroll.max_offset().height;
        self.last_scroll_offset = next;
        self.follow_bottom = max + next <= slack;
        if self.follow_bottom {
            self.unread_while_scrolled = false;
        }
    }

    /// New text arrived: it is followed down, or marked unseen without moving.
    /// Returns whether the transcript stayed at its end.
    pub fn new_content(&mut self) -> bool {
        if self.follow_bottom {
            self.scroll.scroll_to_bottom();
            true
        } else {
            self.unread_while_scrolled = true;
            false
        }
    }

    /// The reply streaming into `conversation`, if one is. A reply for another
    /// conversation is neither drawn nor scrolled there (R2).
    #[must_use]
    pub fn partial_for(&self, conversation: &str) -> Option<&str> {
        self.stream
            .as_ref()
            .filter(|stream| stream.conversation_id == conversation)
            .map(|stream| stream.partial.as_str())
    }

    /// Whether the transcript of `conversation` offers the way back to its end, and
    /// if so whether it says text arrived unseen. `None` while the reader is at the end.
    #[must_use]
    pub fn way_down(&self, conversation: &str, slack: Pixels) -> Option<bool> {
        let tracked = self.transcript_conversation.as_deref() == Some(conversation);
        let away = tracked && (!self.follow_bottom || !self.at_end(slack));
        away.then_some(self.unread_while_scrolled)
    }

    /// Sends the reader back to the end, following again and clearing the mark.
    pub fn jump_to_bottom(&mut self) {
        self.follow_bottom = true;
        self.unread_while_scrolled = false;
        self.scroll.scroll_to_bottom();
    }

    /// Brings the transcript's tracking up to date for `conversation`. A conversation
    /// that is not the one the marks describe starts at its end with no mark.
    pub fn sync_transcript(&mut self, conversation: &str, slack: Pixels) {
        if self.transcript_conversation.as_deref() == Some(conversation) {
            self.sync_follow(slack);
            return;
        }
        self.transcript_conversation = Some(conversation.to_owned());
        self.pending_clear = false;
        self.keyboard_reply = None;
        self.jump_to_bottom();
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
    /// The stored conversation whose last question failed, offering Retry.
    Failure,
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
            ContextChip::RecentTerminalOutput { text: x, .. },
            ContextChip::RecentTerminalOutput { text: y, .. },
        ) => x == y,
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
