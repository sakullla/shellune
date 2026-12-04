//! Built-in AI Assistant state: provider library, device-local conversation
//! history, explicit context chips, streaming cancellation, and provider editor
//! state (R1, R5, R6, R9, R11).
//!
//! Deliberately contains zero external MCP Client state or configuration (R9).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Entity, ScrollHandle};

use shellune_ai::{ContextChip, ExplicitContext};
use shellune_core::{
    AiProtocol, AiProviderBook, AiProviderConfig, AiProviderId, AiProviderProblem,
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

    /// Looks up one conversation by key (`"global"`, `"host:<uuid>"`, etc.).
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AiConversation> {
        self.book.get(id)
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
    pub had_api_key: bool,
}

pub struct AiProviderEditor {
    /// Existing provider id, or `None` when adding a new provider.
    pub id: Option<AiProviderId>,
    /// Identity of this particular opening, including repeated edits of one provider.
    pub generation: u64,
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
}

/// Active streaming AI request state (R1, R5).
pub struct AiStreamState {
    /// Monotonic request identifier to ignore stale events after cancellation.
    pub request_id: u64,
    /// Cooperative cancellation flag shared with the background SSE reader.
    pub cancel: Arc<AtomicBool>,
    /// Conversation key receiving the response.
    pub conversation_id: String,
    /// Provider used for this turn.
    pub provider_id: AiProviderId,
    /// Accumulated assistant text received so far.
    pub partial: String,
}

impl AiStreamState {
    /// Signals immediate cancellation of the in-flight streaming request.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// The last turn sent from the panel, kept so a failed or stopped turn can be sent
/// again as it was (ADR-4).
#[derive(Clone, Debug, Default)]
pub struct AiLastRequest {
    /// The words of the prompt, trimmed.
    pub prompt: String,
    /// The context chips that went with it.
    pub chips: ExplicitContext,
}

/// Interactive state of the Built-in AI Assistant panel (R5, R6).
pub struct AiPanelState {
    /// User-selected provider override (falls back to default provider when `None`).
    pub selected_provider: Option<AiProviderId>,
    /// Explicitly attached context chips (empty by default — R6).
    pub context: ExplicitContext,
    /// Multi-line prompt composer (lazily created with GPUI context).
    pub prompt: Option<Entity<TextArea>>,
    /// In-flight streaming request, if any.
    pub stream: Option<AiStreamState>,
    /// Monotonic counter for stream request ids.
    pub next_request_id: u64,
    /// Last structured error message (secret-redacted).
    pub error: Option<String>,
    /// The last turn sent, for "Retry".
    pub last_request: Option<AiLastRequest>,
    /// Whether the last turn failed or was stopped, so it can be sent again.
    pub retryable: bool,
    /// Whether "Clear chat" is waiting for its inline confirmation.
    pub pending_clear: bool,
    /// Whether the transcript follows new text down; a scroll up away from the end
    /// stops it until the reader comes back to the end or sends again.
    pub follow_bottom: bool,
    /// Scroll handle for the conversation transcript.
    pub scroll: ScrollHandle,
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
            context: ExplicitContext::new(),
            prompt: None,
            stream: None,
            next_request_id: 1,
            error: None,
            last_request: None,
            retryable: false,
            pending_clear: false,
            follow_bottom: true,
            scroll: ScrollHandle::new(),
        }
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
        strip_notes(&mut self.context);
        if let Some(last) = self.last_request.as_mut() {
            strip_notes(&mut last.chips);
        }
    }

    /// Scrolls the transcript to its end when it is following new text.
    pub fn follow(&self) {
        if self.follow_bottom {
            self.scroll.scroll_to_bottom();
        }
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
