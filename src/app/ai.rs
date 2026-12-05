//! Built-in AI Assistant state: provider library, device-local conversation
//! history, explicit context chips, streaming cancellation, and provider editor
//! state (R1, R5, R6, R9, R11).
//!
//! Deliberately contains zero external MCP Client state or configuration (R9).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Entity, FocusHandle, Pixels, ScrollHandle, px};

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
        }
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
        strip_notes(&mut self.context);
        if let Some(last) = self.last_request.as_mut() {
            strip_notes(&mut last.chips);
        }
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
