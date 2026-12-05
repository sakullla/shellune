//! Built-in AI Assistant UI and Settings AI Provider management (R1, R3, R5, R6, R9, R11).
//!
//! Deliberately contains zero external MCP Client UI or configuration (R9).
//! Never reads terminal scrollback implicitly: only user-attached chips in
//! [`shellune_ai::ExplicitContext`] are ever sent to a model provider (R6).

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use gpui::prelude::*;
use std::time::Duration;

use gpui::{
    App, Context, Div, FontWeight, KeyDownEvent, MouseButton, ScrollWheelEvent, SharedString,
    Window, div, px, relative,
};

use shellune_ai::{
    AiClient, AiError, ChatMessage, ChatRequest, CommandBlockContext, ContextChip, ExplicitContext,
    HostMetadataContext, NoteContext, StreamEvent, StreamResponse,
};
use shellune_core::{
    AiProtocol, AiProviderConfig, AiProviderId, NoteId, SecretString,
    ai_requires_insecure_http_confirmation, parse_markdown,
};
use shellune_storage::{AiHistoryMessage, AiMessageRole};
use shellune_terminal::BlockStatus;

use super::ShelluneView;
use super::notes::AI_MODAL_WIDTH;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::ai::{
    AiLastRequest, AiProviderEditor, AiProviderOriginal, AiProviderSaveError, AiStreamState,
    AiVaultKeyError,
};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::markdown::{MarkdownOptions, render_markdown};
use crate::app::nav::Destination;
use crate::app::notes::now_unix;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

/// Maximum height of the AI prompt input box before scrolling, before zoom.
const AI_PROMPT_MAX_HEIGHT: f32 = 120.0;

/// Maximum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MAX_HEIGHT: f32 = 360.0;

/// Minimum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MIN_HEIGHT: f32 = 160.0;

/// What the AI dialog draws around its transcript, before zoom: the window margin,
/// the dialog's header, the toolbar, the composer with its hint and the padding. The
/// transcript gets what the window leaves, so the composer stays inside a small window.
const AI_MODAL_CHAT_CHROME: f32 = 250.0;

/// How many recent command blocks the attach menu offers.
const AI_ATTACH_BLOCKS: usize = 20;

/// How close to the end of the transcript still counts as "at the end", before zoom.
const AI_FOLLOW_SLACK: f32 = 24.0;

/// The widest a message bubble is drawn, as a share of the transcript.
const AI_BUBBLE_SHARE: f32 = 0.88;

/// The action deferred while an edited provider asks whether to keep or discard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AiProviderLeaveIntent {
    Cancel,
    Add,
    Edit(AiProviderId),
    SettingsCategory(super::settings::Category),
    SettingsItem(super::settings::Category, usize),
    SettingsStepCategory(isize),
    SettingsStepItem(isize),
    SettingsSearch(super::settings::Item),
    Destination(Destination),
    ActivateSession(shellune_core::SessionId),
}

/// Maximum number of prior turns sent as conversation history to the model.
const MAX_HISTORY_TURNS_SENT: usize = 20;

/// Messages sent from the background streaming AI thread to GPUI.
enum AiStreamMsg {
    Delta(String),
    Finished(Result<StreamResponse, AiError>),
}

/// Zero-polling async queue from a background OS thread to GPUI's executor,
/// built strictly on `std::sync::Mutex` and `futures_channel::oneshot`.
struct AiStreamQueue {
    state: Mutex<AiStreamQueueState>,
}

struct AiStreamQueueState {
    items: VecDeque<AiStreamMsg>,
    closed: bool,
    waiter: Option<oneshot::Sender<()>>,
}

impl AiStreamQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(AiStreamQueueState {
                items: VecDeque::new(),
                closed: false,
                waiter: None,
            }),
        })
    }

    fn push(&self, msg: AiStreamMsg) {
        let waiter = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.items.push_back(msg);
            state.waiter.take()
        };
        if let Some(tx) = waiter {
            let _ = tx.send(());
        }
    }

    fn close(&self) {
        let waiter = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closed = true;
            state.waiter.take()
        };
        if let Some(tx) = waiter {
            let _ = tx.send(());
        }
    }

    async fn next(&self) -> Option<AiStreamMsg> {
        loop {
            let rx = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(item) = state.items.pop_front() {
                    return Some(item);
                }
                if state.closed {
                    return None;
                }
                let (tx, rx) = oneshot::channel();
                state.waiter = Some(tx);
                rx
            };
            let _ = rx.await;
        }
    }
}

impl ShelluneView {
    /// Whether the Built-in AI Assistant module is enabled on this device (R1).
    #[must_use]
    pub fn ai_enabled(&self) -> bool {
        self.ai_enabled
    }

    /// Toggles the Built-in AI Assistant module (R1).
    ///
    /// Turning it off immediately cancels any active streaming request, hides all
    /// AI panels/palette/context-menu entries, and preserves configured providers,
    /// Vault API keys, and device-local chat history.
    pub fn set_ai_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.ai_enabled == enabled {
            return;
        }
        self.ai_enabled = enabled;
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| pane.set_ai_enabled(enabled, cx));
        }
        if !enabled {
            self.ai_cancel_stream(cx);
            if self.tool == Some(Tool::Ai) {
                self.tool = None;
            }
            if self.session_side_panel == Some(super::SessionSidePanel::Ai) {
                self.session_side_panel = None;
            }
            self.drop_ai_pickers();
            self.ai_panel.pending_clear = false;
        }
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Opens the Built-in AI Assistant: as a session side panel when viewing a
    /// session, or as a standalone modal dialog from Home/Settings (R5).
    pub fn open_ai_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        // The AI takes the place of the notes: an edited note draft on screen asks
        // first, and the AI opens once the draft is discarded (ADR-5).
        if self.notes_editor_shown()
            && self.notes_ask_before(crate::app::notes::LeaveEditor::OpenAi, cx)
        {
            return;
        }
        self.ensure_ai_prompt_field(cx);
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        self.ai_panel.sync_transcript(&conversation, slack);
        if self.shows_terminal(self.workspace.destination()) && self.active.is_some() {
            if let Some(session_id) = self.active
                && self.files.is_open(session_id)
            {
                self.toggle_files(session_id, cx);
            }
            if self.tool == Some(Tool::Notes) || self.tool == Some(Tool::Ai) {
                self.tool = None;
            }
            self.session_side_panel = Some(super::SessionSidePanel::Ai);
        } else {
            self.open_tool(Tool::Ai, cx);
        }
        self.focus_ai_prompt_pending = true;
        cx.notify();
    }

    /// Whether the session's AI side panel is currently drawn on screen.
    pub(super) fn ai_side_panel_drawn(&self) -> bool {
        self.session_side_panel == Some(super::SessionSidePanel::Ai)
            && self.ai_enabled
            && self.tool.is_none()
            && self.shows_terminal(self.workspace.destination())
            && !self.active.is_some_and(|id| self.files.is_open(id))
    }

    /// Toggles the Built-in AI Assistant side panel in the active session (R5).
    pub fn toggle_ai_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        if self.session_side_panel == Some(super::SessionSidePanel::Ai) {
            self.session_side_panel = None;
            self.drop_ai_pickers();
            self.ai_panel.pending_clear = false;
            self.markdown_selection.clear();
            cx.notify();
        } else {
            self.markdown_selection.clear();
            self.open_ai_panel(cx);
        }
    }

    /// Explicitly attaches one Runbook note as an AI context chip and opens AI (R3).
    pub fn attach_note_to_ai(&mut self, note_id: NoteId, cx: &mut Context<Self>) {
        if !self.ai_enabled || !self.notes_enabled {
            return;
        }
        let Some(note) = self.notes.get(note_id) else {
            return;
        };
        self.ai_panel
            .context
            .push(ContextChip::Note(NoteContext::from_note(note)));
        let locale = self.workspace.locale();
        self.toast(
            Tone::Positive,
            copy::notes_for(locale).toast_attached_ai,
            None,
            cx,
        );
        self.open_ai_panel(cx);
    }

    /// Explicitly attaches selected terminal text to AI context and opens AI (R6).
    pub fn attach_selection_text_to_ai(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.ai_enabled || text.trim().is_empty() {
            return;
        }
        let label = self.active.map(|id| self.tab_title(id));
        self.ai_panel
            .context
            .push(ContextChip::SelectedTerminalText { label, text });
        self.open_ai_panel(cx);
    }

    /// Reads the active terminal's current selection and attaches it explicitly (R6).
    pub fn ai_attach_active_selection(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let selected = self
            .active_pane()
            .and_then(|pane| pane.read(cx).selected_text())
            .filter(|text| !text.trim().is_empty());
        let Some(text) = selected else {
            self.toast(
                Tone::Warning,
                copy::ai_for(self.workspace.locale()).no_selection_toast,
                None,
                cx,
            );
            return;
        };
        self.attach_selection_text_to_ai(text, cx);
    }

    /// Attaches one OSC 133/633 command block explicitly to the pending AI turn (R6).
    pub fn ai_attach_command_block(&mut self, block: CommandBlockContext, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        self.ai_panel.context.push(ContextChip::CommandBlock(block));
        cx.notify();
    }

    /// Attaches desensitized metadata for the active session's saved host (R6).
    pub fn ai_attach_active_host_metadata(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let (host_id, _) = self.active_session_host_and_group();
        let Some(record) = host_id.and_then(|id| self.book.connection(id)) else {
            self.toast(
                Tone::Warning,
                copy::ai_for(self.workspace.locale()).no_host_toast,
                None,
                cx,
            );
            return;
        };
        let meta = HostMetadataContext::from_connection(&record);
        self.ai_panel.context.push(ContextChip::HostMetadata(meta));
        cx.notify();
    }

    /// Removes one visible context chip before sending (R6).
    pub fn ai_remove_context_chip(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.ai_panel.context.remove(index).is_some() {
            cx.notify();
        }
    }

    /// Selects which configured provider the AI panel uses (R5).
    pub fn ai_select_provider(&mut self, provider_id: AiProviderId, cx: &mut Context<Self>) {
        if self.ai_providers.get(provider_id).is_some() {
            self.ai_panel.selected_provider = Some(provider_id);
            // A failed turn keeps its reason and its Retry, which now goes to the
            // provider just picked; a reason a turn could not start was about the
            // provider before.
            self.ai_panel.clear_start_error();
            cx.notify();
        }
    }

    /// The conversation id for the current session or global workspace.
    #[must_use]
    pub(super) fn ai_conversation_id(&self) -> String {
        let (host_id, _) = self.active_session_host_and_group();
        if let Some(host_id) = host_id {
            return format!("host:{host_id}");
        }
        if let Some(session_id) = self.active {
            return format!("session:{session_id}");
        }
        "global".to_owned()
    }

    /// The currently selected provider (or configured default).
    #[must_use]
    pub(super) fn active_ai_provider(&self) -> Option<&AiProviderConfig> {
        self.ai_panel
            .selected_provider
            .and_then(|id| self.ai_providers.get(id))
            .or_else(|| self.ai_providers.default_provider())
    }

    fn ensure_ai_prompt_field(&mut self, cx: &mut Context<Self>) {
        if self.ai_panel.prompt.is_some() {
            return;
        }
        let placeholder = copy::ai_for(self.workspace.locale()).prompt_placeholder;
        let metrics = self.metrics();
        let area = cx.new(|cx| {
            let mut area = TextArea::new("", metrics.scale(AI_PROMPT_MAX_HEIGHT), cx);
            area.set_placeholder(placeholder, cx);
            area
        });
        // Send is available only while there is something to send.
        cx.observe(&area, |_, _, cx| cx.notify()).detach();
        // Shift+Tab leaves the composer for the transcript, whose keys scroll it;
        // Tab there comes back (R1, R2).
        let transcript = self
            .ai_panel
            .transcript_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        area.update(cx, |area, _cx| {
            area.on_tab(move |back, window, _app| {
                if back {
                    window.focus(&transcript);
                }
                back
            });
        });
        self.ai_panel.prompt = Some(area);
    }

    /// Closes any drop-down the AI panel opened: the provider, the attach menu, the
    /// more-actions menu and a reply's append-to-note list.
    pub(super) fn drop_ai_pickers(&mut self) {
        if matches!(
            self.open_picker_kind(),
            Some(
                PickerKind::AiProvider
                    | PickerKind::AiAttach
                    | PickerKind::AiMore
                    | PickerKind::AiAppendNote(_)
            )
        ) {
            self.open_picker = None;
        }
    }

    /// Puts an example question in the composer and gives it the keyboard.
    fn ai_use_example(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.clone() {
            area.update(cx, |area, cx| area.replace_all(text, cx));
            window.focus(area.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Follows a wheel over the transcript: a scroll up away from the end stops the
    /// transcript following new text; coming back to the end starts it again. The same
    /// rule covers the keyboard and a dragged scrollbar, which move the offset only.
    fn ai_note_scroll(&mut self, event: &ScrollWheelEvent, window: &Window) {
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        self.ai_panel.sync_transcript(&conversation, slack);
        let next = {
            let handle = &self.ai_panel.scroll;
            let delta = event.delta.pixel_delta(window.line_height());
            let max = handle.max_offset().height;
            (handle.offset().y + delta.y).clamp(-max, px(0.0))
        };
        // `next` runs from zero at the top to `-max` at the end.
        self.ai_panel.note_user_scroll(next, slack);
    }

    /// Cancels an active streaming AI request immediately, preserving any partial
    /// text received so far in device-local history with `cancelled: true` (R1, R5).
    pub fn ai_cancel_stream(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.ai_panel.cancel_active() {
            self.ai_panel.mark_unfinished(&active.conversation_id, None);
            let visible = active.conversation_id == self.ai_conversation_id();
            if !active.partial.trim().is_empty() {
                self.ai_history.push_message(
                    active.conversation_id,
                    Some(active.provider_id),
                    AiHistoryMessage {
                        role: AiMessageRole::Assistant,
                        content: active.partial,
                        created_unix: now_unix(),
                        cancelled: true,
                        context_labels: Vec::new(),
                    },
                );
            }
            let slack = self.metrics().scale(AI_FOLLOW_SLACK);
            if visible {
                let conversation = self.ai_conversation_id();
                self.ai_panel.sync_transcript(&conversation, slack);
                let _ = self.ai_panel.new_content();
            }
            cx.notify();
        }
    }

    /// Clears the current conversation's device-local history (R5).
    pub fn ai_clear_current_conversation(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        self.ai_history.clear_conversation(&conv_id);
        self.drop_ai_pickers();
        self.ai_panel.pending_clear = false;
        // Only this conversation's reasons and its kept turn go with it.
        if self.ai_panel.error_conversation.as_deref() == Some(conv_id.as_str()) {
            self.ai_panel.clear_start_error();
        }
        if self
            .ai_panel
            .last_request
            .as_ref()
            .is_some_and(|last| last.conversation_id == conv_id)
        {
            self.ai_panel.retryable = false;
            self.ai_panel.last_request = None;
        }
        self.ai_panel.transcript_conversation = Some(conv_id);
        self.ai_panel.jump_to_bottom();
        self.toast(
            Tone::Positive,
            copy::ai_for(self.workspace.locale()).toast_history_cleared,
            None,
            cx,
        );
        cx.notify();
    }

    /// Clears all device-local AI conversation history (R5).
    pub fn ai_clear_all_history(&mut self, cx: &mut Context<Self>) {
        self.ai_history.clear_all();
        self.drop_ai_pickers();
        self.ai_panel.pending_clear = false;
        self.ai_panel.retryable = false;
        self.ai_panel.last_request = None;
        self.ai_panel.transcript_conversation = None;
        self.ai_panel.jump_to_bottom();
        self.toast(
            Tone::Positive,
            copy::ai_for(self.workspace.locale()).toast_history_cleared,
            None,
            cx,
        );
        cx.notify();
    }

    /// Sends the current prompt + explicitly attached context chips to the active
    /// AI provider on a background thread and streams SSE deltas into the panel (R5, R6).
    pub fn ai_send_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let prompt_text = self
            .ai_panel
            .prompt
            .as_ref()
            .map(|area| area.read(cx).text().trim().to_owned())
            .unwrap_or_default();
        if prompt_text.is_empty() && self.ai_panel.context.is_empty() {
            return;
        }
        // Take only the explicitly attached context chips for this turn (R6).
        let context = std::mem::take(&mut self.ai_panel.context);
        let conv_id = self.ai_conversation_id();
        match self.ai_dispatch(conv_id, prompt_text, context, cx) {
            Ok(()) => {
                if let Some(area) = self.ai_panel.prompt.as_ref() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                }
            }
            // Nothing was sent: the chips stay attached for the next try.
            Err(context) => self.ai_panel.context = context,
        }
        cx.notify();
    }

    /// Sends the last turn again - its prompt and its chips - after it failed or was
    /// stopped. What is in the composer now is left alone (ADR-4). Only the
    /// conversation that asked it can send it again, and it goes back there (R2).
    pub fn ai_retry_last(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let conversation = self.ai_conversation_id();
        let Some(last) = self.ai_panel.retry_for(&conversation).cloned() else {
            return;
        };
        let _ = self.ai_dispatch(last.conversation_id, last.prompt, last.chips, cx);
        cx.notify();
    }

    /// Starts one turn of `conv_id` with `prompt_text` and `context`. When the turn
    /// cannot start - no provider, a locked Vault - the reason is shown and `context`
    /// is handed back.
    fn ai_dispatch(
        &mut self,
        conv_id: String,
        prompt_text: String,
        context: ExplicitContext,
        cx: &mut Context<Self>,
    ) -> Result<(), ExplicitContext> {
        let Some(provider) = self.active_ai_provider().cloned() else {
            let reason = copy::ai_for(self.workspace.locale()).no_providers;
            self.ai_panel.set_start_error(conv_id, reason);
            cx.notify();
            return Err(context);
        };

        // Resolve API key from encrypted Vault if the provider uses one (R5).
        let api_key: Option<SecretString> = if provider.has_api_key() {
            match self.ai_api_key(provider.id()) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked) => {
                    let strings = copy::ai_for(self.workspace.locale());
                    self.ai_panel
                        .set_start_error(conv_id, strings.vault_locked_body);
                    self.security_begin(Vec::new(), cx);
                    cx.notify();
                    return Err(context);
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(super::security::SecurityPending::AiSecrets, cx);
                    let reason = copy::ai_for(self.workspace.locale()).vault_locked_body;
                    self.ai_panel.set_start_error(conv_id, reason);
                    cx.notify();
                    return Err(context);
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    self.ai_panel.set_start_error(conv_id, reason);
                    cx.notify();
                    return Err(context);
                }
            }
        } else {
            None
        };

        let history: Vec<ChatMessage> = self
            .ai_history
            .get(&conv_id)
            .map(|conv| {
                let start = conv.messages.len().saturating_sub(MAX_HISTORY_TURNS_SENT);
                conv.messages[start..]
                    .iter()
                    .map(|msg| match msg.role {
                        AiMessageRole::User => ChatMessage::user(msg.content.clone()),
                        AiMessageRole::Assistant => ChatMessage::assistant(msg.content.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let display_user_text = if prompt_text.is_empty() {
            context
                .chips()
                .iter()
                .map(ContextChip::summary_label)
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            prompt_text.clone()
        };

        // Record the user message locally.
        self.ai_history.push_message(
            conv_id.clone(),
            Some(provider.id()),
            AiHistoryMessage {
                role: AiMessageRole::User,
                content: display_user_text,
                created_unix: now_unix(),
                cancelled: false,
                context_labels: Vec::new(),
            },
        );
        // Kept so a failed or stopped turn can be sent again as it was.
        self.ai_panel.last_request = Some(AiLastRequest {
            conversation_id: conv_id.clone(),
            prompt: prompt_text.clone(),
            chips: context.clone(),
            failure: None,
        });
        self.ai_panel.retryable = false;
        self.ai_panel.pending_clear = false;
        self.drop_ai_pickers();
        // Sending brings the reader to the end and keeps them there (R2).
        self.ai_panel.transcript_conversation = Some(conv_id.clone());
        self.ai_panel.jump_to_bottom();

        let request = ChatRequest::new(prompt_text)
            .with_history(history)
            .with_context(context);

        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id = self.ai_panel.next_request_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_panel.clear_start_error();
        self.ai_panel.stream = Some(AiStreamState {
            request_id,
            cancel: Arc::clone(&cancel),
            conversation_id: conv_id,
            provider_id: provider.id(),
            partial: String::new(),
        });

        let queue = AiStreamQueue::new();
        let worker_queue = Arc::clone(&queue);
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let client = AiClient::new();
            let result = client.stream_chat(
                &provider,
                api_key.as_ref(),
                &request,
                worker_cancel,
                |event| {
                    if let StreamEvent::TextDelta(delta) = event {
                        worker_queue.push(AiStreamMsg::Delta(delta));
                    }
                },
            );
            worker_queue.push(AiStreamMsg::Finished(result));
            worker_queue.close();
        });

        cx.spawn(async move |view, cx| {
            while let Some(msg) = queue.next().await {
                let keep_going = view
                    .update(cx, |this, cx| {
                        this.handle_ai_stream_msg(request_id, msg, cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        cx.notify();
        Ok(())
    }

    fn handle_ai_stream_msg(
        &mut self,
        request_id: u64,
        msg: AiStreamMsg,
        cx: &mut Context<Self>,
    ) -> bool {
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        let Some(active) = self.ai_panel.stream.as_mut() else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        let visible = active.conversation_id == conversation;
        match msg {
            AiStreamMsg::Delta(delta) => {
                active.partial.push_str(&delta);
                // A scroll of any kind since the last chunk counts before this one lands.
                if visible {
                    self.ai_panel.sync_transcript(&conversation, slack);
                    let _ = self.ai_panel.new_content();
                    cx.notify();
                }
                true
            }
            AiStreamMsg::Finished(result) => {
                let Some(finished) = self.ai_panel.stream.take() else {
                    return false;
                };
                match result {
                    Ok(response) => {
                        let content = if response.content.is_empty() {
                            finished.partial
                        } else {
                            response.content
                        };
                        if !content.trim().is_empty() {
                            self.ai_history.push_message(
                                finished.conversation_id,
                                Some(finished.provider_id),
                                AiHistoryMessage {
                                    role: AiMessageRole::Assistant,
                                    content,
                                    created_unix: now_unix(),
                                    cancelled: false,
                                    context_labels: Vec::new(),
                                },
                            );
                        }
                    }
                    Err(AiError::Cancelled) => {
                        self.ai_panel
                            .mark_unfinished(&finished.conversation_id, None);
                        if !finished.partial.trim().is_empty() {
                            self.ai_history.push_message(
                                finished.conversation_id,
                                Some(finished.provider_id),
                                AiHistoryMessage {
                                    role: AiMessageRole::Assistant,
                                    content: finished.partial,
                                    created_unix: now_unix(),
                                    cancelled: true,
                                    context_labels: Vec::new(),
                                },
                            );
                        }
                    }
                    Err(error) => {
                        // Never leaks raw API key: AiError redacts secrets internally.
                        // The failure and its Retry stay with the conversation that
                        // asked, whichever one is on screen now (R2).
                        self.ai_panel
                            .mark_unfinished(&finished.conversation_id, Some(error.to_string()));
                        if !finished.partial.trim().is_empty() {
                            self.ai_history.push_message(
                                finished.conversation_id,
                                Some(finished.provider_id),
                                AiHistoryMessage {
                                    role: AiMessageRole::Assistant,
                                    content: finished.partial,
                                    created_unix: now_unix(),
                                    cancelled: true,
                                    context_labels: Vec::new(),
                                },
                            );
                        }
                    }
                }
                // The reply lands in its own conversation; another one on screen keeps
                // its position and marks, and only Send becomes available again.
                if visible {
                    self.ai_panel.sync_transcript(&conversation, slack);
                    let _ = self.ai_panel.new_content();
                }
                cx.notify();
                false
            }
        }
    }

    /// Renders the standalone AI Assistant modal dialog (`Tool::Ai`).
    pub(super) fn ai_tool(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        close: fn(&mut Self, &mut Context<Self>),
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let shared = copy::shared_for(self.workspace.locale());
        let dock_button = self.can_dock_side_panel(cx).then(|| {
            components::compact_button("", Variant::Ghost, metrics)
                .id("ai.modal.dock")
                .debug_selector(|| "ai.modal.dock".to_owned())
                .gap(metrics.scale(spacing::HAIRLINE))
                .tooltip(components::tooltip(shared.dock_panel_hint))
                .child(icons::icon(
                    Icon::Sidebar,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_SECONDARY),
                ))
                .child(shared.dock_panel)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.dock_modal_to_side_panel(super::SessionSidePanel::Ai, cx);
                }))
                .into_any_element()
        });
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::Sparkle),
            strings.panel_title.to_owned(),
            None,
            dock_button,
            "ai.close",
            cx,
            close,
        );
        let dismiss = cx.listener(move |this, _event, _window, cx| close(this, cx));
        let chat_max = self.ai_modal_chat_max_height(window);
        let body = self.ai_panel_body(false, chat_max, cx);
        self.modal_with(
            window,
            "tool.ai",
            AI_MODAL_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .pb(metrics.scale(spacing::LOOSE))
                    .child(body)
                    .into_any_element(),
                footer: None,
            },
            ModalBehaviour {
                dismiss: Some(Box::new(dismiss)),
                ..ModalBehaviour::default()
            },
        )
    }

    /// Renders the Built-in AI Assistant session right-side docked panel (`SessionSidePanel::Ai`).
    pub(super) fn ai_side_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let header = self.side_panel_header(super::SessionSidePanel::Ai, cx);

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "ai.side_panel".to_owned())
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .p(metrics.scale(spacing::SNUG))
                    .child(self.ai_panel_body(true, px(0.0), cx)),
            )
    }

    /// The tallest the dialog's transcript is drawn: its comfortable height, or what
    /// the window leaves under the dialog's other parts when that is less, but never
    /// below a few lines.
    fn ai_modal_chat_max_height(&self, window: &Window) -> gpui::Pixels {
        let metrics = self.metrics();
        (window.viewport_size().height - metrics.scale(AI_MODAL_CHAT_CHROME))
            .min(metrics.scale(AI_MODAL_CHAT_MAX_HEIGHT))
            .max(metrics.scale(AI_MODAL_CHAT_MIN_HEIGHT) * 0.75)
    }

    /// The panel's body. `modal_chat_max` bounds the dialog's transcript; the side
    /// panel's fills the panel instead.
    fn ai_panel_body(
        &mut self,
        in_side_panel: bool,
        modal_chat_max: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let active_provider = self.active_ai_provider().cloned();
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .sync_transcript(&conv_id, metrics.scale(AI_FOLLOW_SLACK));
        let messages = self
            .ai_history
            .get(&conv_id)
            .map(|conv| conv.messages.as_slice())
            .unwrap_or(&[]);

        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .when(in_side_panel, |d| d.h_full().min_h_0());

        root = root.child(self.ai_toolbar(!messages.is_empty(), cx));
        if self.ai_panel.pending_clear && !messages.is_empty() {
            root = root.child(self.ai_clear_confirm_bar(cx));
        }

        // Read error banners for providers or local history.
        if let Some(problem) = self.ai_providers.read_problem() {
            root = root.child(
                components::banner(Tone::Danger, metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(format!("{} ({problem})", strings.providers_read_error)),
                ),
            );
        }
        if let Some(problem) = self.ai_history.read_problem() {
            root = root.child(
                components::banner(Tone::Warning, metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(format!("{} ({problem})", strings.history_read_error)),
                ),
            );
        }

        if let Some(problem) = self.ai_history.write_problem() {
            root = root.child(
                components::banner(Tone::Warning, metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(SharedString::from(problem.to_owned())),
                ),
            );
        }

        // Vault locked guidance when selected provider requires an encrypted API key (R5).
        if let Some(ref provider) = active_provider
            && provider.has_api_key()
            && self.vault_locked()
        {
            root = root.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "ai.vault_locked".to_owned())
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HALF))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(metrics.caption_size())
                                    .child(strings.vault_locked_title),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .whitespace_normal()
                                    .child(strings.vault_locked_body),
                            ),
                    )
                    .child(
                        components::compact_button(strings.unlock_vault, Variant::Primary, metrics)
                            .id("ai.unlock_vault")
                            .debug_selector(|| "ai.unlock_vault".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.security_begin(Vec::new(), cx);
                            })),
                    ),
            );
        }

        // Transcript: the panel's main surface. The conversation sits straight on the
        // canvas - no card and no second border - so a reply's Markdown and code get the
        // whole width; it scrolls on its own and follows new text down until the reader
        // scrolls away from its end (R1, R2, R8).
        let slack = metrics.scale(AI_FOLLOW_SLACK);
        let way_down = self.ai_panel.way_down(&conv_id, slack);

        let mut lines = div()
            .id("ai.transcript.lines")
            .debug_selector(|| "ai.transcript.lines".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .when(in_side_panel, |d| d.flex_1().min_h_0().overflow_y_scroll())
            .when(!in_side_panel, |d| {
                d.min_h(metrics.scale(AI_MODAL_CHAT_MIN_HEIGHT).min(modal_chat_max))
                    .max_h(modal_chat_max)
                    .overflow_y_scroll()
            })
            .track_scroll(&self.ai_panel.scroll)
            // A transparent rule that the accent fills while the keys scroll the
            // transcript, so where the keyboard is stays visible without moving text.
            .border_1()
            .border_color(gpui::transparent_black())
            .rounded(px(radius::SMALL))
            .when_some(self.ai_panel.transcript_focus.as_ref(), |lines, focus| {
                lines
                    .track_focus(focus)
                    .focus(|style| style.border_color(theme::swatch(palette::ACCENT)))
            })
            // Reading a reply or pressing its Copy/Insert/Run must not take the
            // keyboard from the composer: the transcript is reached by Shift+Tab, not
            // by a click (R1).
            .on_mouse_down(MouseButton::Left, |_event, window, _cx| {
                window.prevent_default();
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let modifiers = &event.keystroke.modifiers;
                if event.keystroke.key == "tab"
                    && !modifiers.shift
                    && modifiers.number_of_modifiers() == 0
                {
                    if let Some(area) = this.ai_panel.prompt.as_ref() {
                        window.focus(area.read(cx).focus_handle());
                        cx.stop_propagation();
                    }
                    return;
                }
                let max = this.ai_panel.scroll.max_offset().height;
                let page = this.ai_panel.scroll.bounds().size.height;
                let offset = this.ai_panel.scroll.offset().y;
                let next = match event.keystroke.key.as_str() {
                    "home" => px(0.0),
                    "end" => -max,
                    "pageup" => (offset + page).min(px(0.0)),
                    "pagedown" => (offset - page).max(-max),
                    _ => return,
                };
                this.ai_panel.scroll.set_offset(gpui::point(px(0.0), next));
                let slack = this.metrics().scale(AI_FOLLOW_SLACK);
                this.ai_panel.sync_follow(slack);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, _cx| {
                this.ai_note_scroll(event, window);
            }));

        // A reply streaming into another conversation is not drawn here (R2).
        let partial = self.ai_panel.partial_for(&conv_id);
        if messages.is_empty() && partial.is_none() {
            lines = lines.child(self.ai_empty_state(cx));
        } else {
            for (idx, msg) in messages.iter().enumerate() {
                lines = lines.child(self.render_ai_message(idx, msg, cx));
            }
        }
        if let Some(partial) = partial {
            lines = lines.child(self.ai_streaming_bubble(partial));
        }
        root = root.child(
            div()
                .debug_selector(|| "ai.transcript".to_owned())
                .relative()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .bg(theme::swatch(palette::CANVAS))
                .when(in_side_panel, |d| d.flex_1().min_h_0())
                .child(lines)
                // Dragging the bar moves only the handle; the render-time sync above
                // reads the new offset into following and the unread mark (R2).
                .child(crate::app::scrollbar::bar(
                    "ai.transcript.scrollbar",
                    self.ai_panel.scroll.clone(),
                ))
                .when_some(way_down, |panel, unread| {
                    panel.child(self.ai_scroll_affordance(unread, cx))
                }),
        );

        // The last turn failed or was stopped: say so, and offer to send it again.
        if let Some(problem) = self.ai_retry_banner(&conv_id, cx) {
            root = root.child(problem);
        }

        // The chips, their one privacy line and the composer are one input area under a
        // single rule, outside the transcript so the words can always be reached (R1, R2).
        let mut input = div()
            .debug_selector(|| "ai.input".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .pt(metrics.scale(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(self.ai_context_row(cx));
        if !self.ai_panel.context.is_empty() {
            input = input.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "ai.privacy_hint".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(icons::icon(
                        Icon::Info,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(strings.context_privacy_hint),
                    ),
            );
        }

        // A reply streaming into another conversation keeps its Stop and its outcome
        // there; this one says why Send waits instead of silently doing nothing (R2).
        if self.ai_panel.streaming_elsewhere(&conv_id) {
            input = input.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "ai.streaming_elsewhere".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(components::loading_indicator(metrics))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(strings.streaming_elsewhere),
                    ),
            );
        }

        root.child(input.child(self.ai_composer(&conv_id, active_provider.is_some(), cx)))
    }

    /// The way back to the newest text, drawn over the bottom of the transcript: it
    /// says when text arrived unseen and always restores following (R2, R8).
    fn ai_scroll_affordance(&self, unread: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let label = if unread {
            format!("{} · {}", strings.new_content, strings.scroll_to_bottom)
        } else {
            strings.scroll_to_bottom.to_owned()
        };
        let tone = if unread {
            palette::ACCENT
        } else {
            palette::TEXT_SECONDARY
        };
        div()
            .absolute()
            .left(px(0.0))
            .right(px(0.0))
            .bottom(metrics.scale(spacing::TIGHT))
            .flex()
            .justify_center()
            .child(
                components::floating_bar(metrics)
                    .id("ai.transcript.jump")
                    .debug_selector(|| "ai.transcript.jump".to_owned())
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_panel.jump_to_bottom();
                        cx.notify();
                    }))
                    .child(icons::icon(
                        Icon::ChevronDown,
                        metrics.small_icon_size(),
                        theme::swatch(tone),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(tone))
                            .child(label),
                    ),
            )
    }

    /// The panel's first row: which provider answers, and the more-actions menu.
    fn ai_toolbar(&self, has_messages: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .debug_selector(|| "ai.toolbar".to_owned());

        if self.ai_providers.providers().is_empty() {
            bar = bar
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "ai.no_providers".to_owned())
                        .child(strings.no_providers),
                )
                .child(
                    components::compact_button(
                        strings.open_provider_settings,
                        Variant::Primary,
                        metrics,
                    )
                    .flex_none()
                    .id("ai.open_settings")
                    .debug_selector(|| "ai.open_settings".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_ai_provider_settings(cx);
                    })),
                );
        } else {
            let active = self.active_ai_provider();
            let selected_id = active.map(AiProviderConfig::id);
            let label = active.map_or_else(
                || {
                    copy::shared_for(self.workspace.locale())
                        .select_placeholder
                        .to_owned()
                },
                |provider| provider.name().to_owned(),
            );
            let model = active.map(|provider| SharedString::from(provider.model().to_owned()));
            let items: Vec<PickerItem> = self
                .ai_providers
                .providers()
                .iter()
                .enumerate()
                .map(|(idx, provider)| {
                    PickerItem::new(
                        format!("ai.provider.pick.{idx}"),
                        provider.name().to_owned(),
                    )
                    .detail(format!(
                        "{} · {}",
                        ai_protocol_label(provider.protocol(), self.workspace.locale()),
                        provider.model()
                    ))
                    .chosen(selected_id == Some(provider.id()))
                })
                .collect();
            bar = bar.child(div().flex_1().min_w_0().child(self.select_control(
                PickerKind::AiProvider,
                "ai.provider.trigger",
                label,
                model,
                true,
                items,
                |this, index, _window, cx| {
                    if let Some(id) = this
                        .ai_providers
                        .providers()
                        .get(index)
                        .map(AiProviderConfig::id)
                    {
                        this.ai_select_provider(id, cx);
                    }
                },
                cx,
            )));
        }

        let more_items = vec![
            PickerItem::new("ai.more.settings", strings.provider_settings).icon(Icon::Settings),
            PickerItem::new("ai.clear_chat", strings.clear_chat)
                .icon(Icon::Trash)
                .enabled(has_messages),
        ];
        let count = more_items.len();
        bar.child(
            div()
                .relative()
                .flex()
                .flex_none()
                .child(
                    components::icon_only_button(Icon::More, metrics)
                        .id("ai.more")
                        .debug_selector(|| "ai.more".to_owned())
                        .tooltip(components::tooltip(strings.more_actions))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.toggle_picker(PickerKind::AiMore, count, window, cx);
                        })),
                )
                .children(self.picker_popover(
                    PickerKind::AiMore,
                    more_items,
                    |this, index, _window, cx| match index {
                        0 => this.open_ai_provider_settings(cx),
                        _ => {
                            this.ai_panel.pending_clear = true;
                            cx.notify();
                        }
                    },
                    cx,
                )),
        )
    }

    /// The question before the conversation is cleared.
    fn ai_clear_confirm_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        components::banner(Tone::Danger, metrics)
            .debug_selector(|| "ai.clear_confirm_bar".to_owned())
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .whitespace_normal()
                    .child(strings.clear_prompt),
            )
            .child(
                components::compact_button(strings.clear_confirm, Variant::Danger, metrics)
                    .id("ai.clear.confirm")
                    .debug_selector(|| "ai.clear.confirm".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_clear_current_conversation(cx);
                    })),
            )
            .child(
                components::compact_button(strings.cancel, Variant::Ghost, metrics)
                    .id("ai.clear.cancel")
                    .debug_selector(|| "ai.clear.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_panel.pending_clear = false;
                        cx.notify();
                    })),
            )
    }

    /// What an empty conversation shows: what the assistant is for and three
    /// questions that fill the composer when pressed.
    fn ai_empty_state(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mut state = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::SNUG))
            .debug_selector(|| "ai.empty_chat".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::NARROW))
                    .child(icons::icon(
                        Icon::Sparkle,
                        metrics.small_icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.empty_title),
                    ),
            )
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .child(strings.empty_chat),
            );
        for (idx, example) in [
            strings.example_one,
            strings.example_two,
            strings.example_three,
        ]
        .into_iter()
        .enumerate()
        {
            let hover = theme::swatch(palette::SURFACE_HOVER);
            state = state.child(
                div()
                    .id(("ai.example", idx))
                    .debug_selector(move || format!("ai.example.{idx}"))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::NARROW))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::RAISED))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .whitespace_normal()
                    .child(example)
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.ai_use_example(example, window, cx);
                    })),
            );
        }
        state
    }

    /// The reply still arriving, drawn as the assistant's message is drawn.
    fn ai_streaming_bubble(&self, partial: &str) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let mut bubble = ai_bubble(true, metrics)
            .debug_selector(|| "ai.streaming".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::ACCENT))
                            .child(strings.streaming),
                    )
                    .child(components::loading_indicator(metrics)),
            );
        if !partial.trim().is_empty() {
            let blocks = parse_markdown(partial);
            let options = MarkdownOptions::new("ai.stream", locale)
                .with_selection(self.markdown_selection.clone());
            bubble = bubble.child(render_markdown(&blocks, &options, metrics));
        }
        ai_bubble_row(true).child(bubble)
    }

    /// The banner under the transcript of `conversation` after a turn there failed,
    /// was stopped or could not start, with "Retry" while that turn is kept. Another
    /// conversation's failure is neither shown nor retried here (R2).
    fn ai_retry_banner(&self, conversation: &str, cx: &mut Context<Self>) -> Option<Div> {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let retry = self.ai_panel.retry_for(conversation);
        let (tone, selector, text) = match (self.ai_panel.start_error_for(conversation), retry) {
            (Some(error), _) => (Tone::Danger, "ai.error", error.to_owned()),
            (None, Some(last)) => match last.failure.as_ref() {
                Some(failure) => (Tone::Danger, "ai.error", failure.clone()),
                None => (
                    Tone::Warning,
                    "ai.stopped",
                    strings.stopped_notice.to_owned(),
                ),
            },
            (None, None) => return None,
        };
        let can_retry = retry.is_some();
        Some(
            components::banner(tone, metrics)
                .debug_selector(move || selector.to_owned())
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(SharedString::from(text)),
                )
                .when(can_retry, |banner| {
                    banner.child(
                        components::compact_button(strings.retry, Variant::Secondary, metrics)
                            .flex_none()
                            .id("ai.retry")
                            .debug_selector(|| "ai.retry".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.ai_retry_last(cx);
                            })),
                    )
                }),
        )
    }

    /// The "+ Attach" menu and the chips attached so far, each removable (R6).
    fn ai_context_row(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let items = if self.picker_is_open(PickerKind::AiAttach) {
            self.ai_attach_items(cx).0
        } else {
            Vec::new()
        };
        let mut row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "ai.context.chips".to_owned())
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .child(
                        components::compact_button(strings.attach_menu, Variant::Ghost, metrics)
                            .id("ai.attach.trigger")
                            .debug_selector(|| "ai.attach.trigger".to_owned())
                            .on_click(cx.listener(|this, _event, window, cx| {
                                cx.stop_propagation();
                                let count = this.ai_attach_items(cx).0.len();
                                this.toggle_picker(PickerKind::AiAttach, count, window, cx);
                            })),
                    )
                    .children(self.picker_popover(
                        PickerKind::AiAttach,
                        items,
                        |this, index, _window, cx| this.ai_attach_pick(index, cx),
                        cx,
                    )),
            );
        for (idx, chip) in self.ai_panel.context.chips().iter().enumerate() {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .max_w_full()
                    .gap(metrics.scale(spacing::HALF))
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HALF))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::RAISED))
                    .debug_selector(move || format!("ai.chip.{idx}"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(chip.summary_label())),
                    )
                    .child(
                        div()
                            .id(("ai.chip.remove", idx))
                            .debug_selector(move || format!("ai.chip.remove.{idx}"))
                            .flex_none()
                            .cursor_pointer()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.ai_remove_context_chip(idx, cx);
                            }))
                            .child("×"),
                    ),
            );
        }
        row
    }

    /// The choices of the attach menu - the selection, the host, then the latest
    /// command blocks, newest first - and the block each row attaches.
    fn ai_attach_items(&self, cx: &App) -> (Vec<PickerItem>, Vec<CommandBlockContext>) {
        let strings = copy::ai_for(self.workspace.locale());
        let mut items = vec![
            PickerItem::new("ai.attach.selection", strings.attach_menu_selection)
                .detail(strings.attach_menu_selection_detail)
                .icon(Icon::Terminal),
            PickerItem::new("ai.attach.host", strings.attach_menu_host)
                .detail(strings.attach_menu_host_detail)
                .icon(Icon::Server),
        ];
        let blocks = self
            .active_pane()
            .map(|pane| pane.read(cx).command_blocks())
            .unwrap_or_default();
        let mut contexts = Vec::new();
        for (idx, block) in blocks.iter().rev().take(AI_ATTACH_BLOCKS).enumerate() {
            let exit_code = match block.status {
                BlockStatus::Exited(code) => Some(code),
                BlockStatus::Running | BlockStatus::Unknown => None,
            };
            let (status, tone) = match block.status {
                BlockStatus::Running => (strings.block_running.to_owned(), Tone::Accent),
                BlockStatus::Unknown => (strings.block_ended.to_owned(), Tone::Neutral),
                BlockStatus::Exited(code) => (
                    copy::fill(strings.block_exit, &[("code", &code.to_string())]),
                    if code == 0 {
                        Tone::Positive
                    } else {
                        Tone::Danger
                    },
                ),
            };
            let label = block
                .command
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map_or_else(|| format!("#{}", idx + 1), str::to_owned);
            let mut item = PickerItem::new(format!("ai.block.pick.{idx}"), label)
                .icon(Icon::Play)
                .badge(status, tone);
            if let Some(duration) = block.duration {
                item = item.detail(block_duration(duration));
            }
            items.push(item);
            contexts.push(CommandBlockContext {
                command: block.command.clone(),
                output: block.output.clone(),
                exit_code,
                cwd: None,
            });
        }
        if contexts.is_empty() {
            items.push(
                PickerItem::new("ai.block_picker.empty", strings.no_command_blocks)
                    .icon(Icon::Info)
                    .enabled(false),
            );
        }
        (items, contexts)
    }

    /// Takes the attach menu's row `index`.
    fn ai_attach_pick(&mut self, index: usize, cx: &mut Context<Self>) {
        match index {
            0 => self.ai_attach_active_selection(cx),
            1 => self.ai_attach_active_host_metadata(cx),
            n => {
                let (_, mut contexts) = self.ai_attach_items(cx);
                if n - 2 < contexts.len() {
                    let block = contexts.swap_remove(n - 2);
                    self.ai_attach_command_block(block, cx);
                }
            }
        }
    }

    /// The prompt, Send or Stop, and the keys that send. Stop belongs to the
    /// conversation the reply streams into; elsewhere Send says it waits (R2).
    fn ai_composer(&self, conversation: &str, has_provider: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let has_text = self
            .ai_panel
            .prompt
            .as_ref()
            .is_some_and(|area| !area.read(cx).text().trim().is_empty());
        let mut row = div()
            .flex()
            .flex_none()
            .items_end()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0();
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            row = row.child(div().flex_1().min_w_0().child(area.clone()));
        }
        let elsewhere = self.ai_panel.streaming_elsewhere(conversation);
        if self.ai_panel.is_streaming() && !elsewhere {
            row = row.child(
                components::button(strings.stop, Variant::Danger, metrics)
                    .flex_none()
                    .id("ai.cancel")
                    .debug_selector(|| "ai.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_cancel_stream(cx);
                    })),
            );
        } else {
            let blocked = if elsewhere {
                Some(strings.streaming_elsewhere)
            } else if !has_provider {
                Some(strings.send_needs_provider)
            } else if !has_text && self.ai_panel.context.is_empty() {
                Some(strings.send_needs_text)
            } else {
                None
            };
            let state = if blocked.is_some() {
                ControlState::Disabled
            } else {
                ControlState::Resting
            };
            let send =
                components::button_with_state(strings.send, Variant::Primary, state, metrics)
                    .flex_none()
                    .id("ai.send")
                    .debug_selector(|| "ai.send".to_owned());
            row = row.child(match blocked {
                Some(reason) => send.tooltip(components::tooltip(reason)),
                None => send.on_click(cx.listener(|this, _event, _window, cx| {
                    this.ai_send_prompt(cx);
                })),
            });
        }
        let send_keys = if cfg!(target_os = "macos") {
            "⌘↵"
        } else {
            "Ctrl+↵"
        };
        let hint = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "ai.send_hint".to_owned())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(components::kbd(send_keys, metrics))
            .child(strings.send_hint)
            .child(div().w(metrics.scale(spacing::TIGHT)))
            .child(components::kbd("↵", metrics))
            .child(strings.newline_hint);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "ai.composer".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let modifiers = &event.keystroke.modifiers;
                if event.keystroke.key == "enter"
                    && modifiers.number_of_modifiers() == 1
                    && modifiers.secondary()
                {
                    cx.stop_propagation();
                    this.ai_send_prompt(cx);
                }
            }))
            .child(row)
            .child(hint)
    }

    fn render_ai_message(&self, idx: usize, msg: &AiHistoryMessage, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::shared_for(locale);
        let is_assistant = msg.role == AiMessageRole::Assistant;
        let role_label = if is_assistant {
            strings.role_assistant
        } else {
            strings.role_user
        };
        let content = msg.content.clone();
        let copied = content.clone();
        let copy_key = SharedString::from(format!("ai.msg.{idx}.copy"));
        let is_copied = self.is_copied_feedback(copy_key.as_ref());

        let header = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(role_label),
            )
            .when(msg.cancelled, |row| {
                row.child(components::chip(
                    strings.cancelled_badge,
                    Tone::Warning,
                    metrics,
                ))
            })
            .child(div().flex_1())
            .child({
                let copy_key_click = copy_key.clone();
                components::icon_only_button(
                    if is_copied { Icon::Check } else { Icon::Copy },
                    metrics,
                )
                .flex_none()
                .id(("ai.msg.copy", idx))
                .debug_selector(move || format!("ai.msg.{idx}.copy"))
                .when(is_copied, |btn| {
                    btn.text_color(theme::swatch(palette::POSITIVE))
                })
                .tooltip(components::tooltip(if is_copied {
                    shared.copied_short
                } else {
                    strings.copy_message
                }))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.copy_text_with_feedback(copied.clone(), copy_key_click.clone(), cx);
                }))
            });

        let mut bubble = ai_bubble(is_assistant, metrics)
            .debug_selector(move || format!("ai.msg.{idx}"))
            .child(header);

        if !is_assistant {
            return ai_bubble_row(false).child(
                bubble.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.body_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(content)),
                ),
            );
        }

        // The reply as Markdown: each code block once, where it was written, with
        // Copy, Insert and Run (Run always behind the terminal's confirmation).
        let blocks = parse_markdown(&content);
        let options = self.markdown_options(format!("ai.msg.{idx}"), cx);
        bubble = bubble.child(render_markdown(&blocks, &options, metrics));

        // R3: Save AI reply as new note or append to existing note (only when notes enabled).
        if self.notes_enabled {
            bubble = bubble.child(self.ai_note_actions(idx, &content, cx));
        }
        ai_bubble_row(true).child(bubble)
    }

    /// A reply's quieter actions: save it as a note, or append it to one picked from
    /// the notes, latest first.
    fn ai_note_actions(&self, idx: usize, content: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let save_body = content.to_owned();
        let first_line = content
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("AI Note")
            .trim()
            .trim_start_matches('#')
            .trim()
            .to_owned();
        let kind = PickerKind::AiAppendNote(idx);
        let has_notes = !self.notes.notes().is_empty();
        let (items, targets) = if self.picker_is_open(kind) {
            self.ai_append_targets()
        } else {
            (Vec::new(), Vec::new())
        };
        let count = self.notes.notes().len();
        let addition = content.to_owned();
        let append = components::compact_button_with_state(
            strings.append_to_note,
            Variant::Ghost,
            if has_notes {
                ControlState::Resting
            } else {
                ControlState::Disabled
            },
            metrics,
        )
        .id(("ai.msg.append_note", idx))
        .debug_selector(move || format!("ai.msg.{idx}.append_note"));
        let append = if has_notes {
            append.on_click(cx.listener(move |this, _event, window, cx| {
                cx.stop_propagation();
                this.toggle_picker(kind, count, window, cx);
            }))
        } else {
            append.tooltip(components::tooltip(strings.no_notes_to_append))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .pt(metrics.scale(spacing::HALF))
            .child(
                components::compact_button(strings.save_as_note, Variant::Ghost, metrics)
                    .id(("ai.msg.save_note", idx))
                    .debug_selector(move || format!("ai.msg.{idx}.save_note"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let _ =
                            this.save_ai_reply_as_note(first_line.clone(), save_body.clone(), cx);
                    })),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .child(append)
                    .children(self.picker_popover(
                        kind,
                        items,
                        move |this, index, _window, cx| {
                            if let Some(&target) = targets.get(index) {
                                let _ = this.append_ai_reply_to_note(target, &addition, cx);
                            }
                        },
                        cx,
                    )),
            )
    }

    /// The notes a reply can be appended to, latest first, and the note each row is.
    /// A row keeps the name it had before the list was sorted: `ai.append.target.{n}`
    /// for the note at `n` in the book.
    fn ai_append_targets(&self) -> (Vec<PickerItem>, Vec<NoteId>) {
        let locale = self.workspace.locale();
        let now = now_unix();
        let mut notes: Vec<(usize, &shellune_core::Note)> =
            self.notes.notes().iter().enumerate().collect();
        notes.sort_by_key(|(_, note)| std::cmp::Reverse(note.updated_unix()));
        notes
            .into_iter()
            .map(|(n, note)| {
                (
                    PickerItem::new(format!("ai.append.target.{n}"), note.title().to_owned())
                        .detail(copy::relative_time(note.updated_unix(), now, locale))
                        .icon(Icon::File),
                    note.id(),
                )
            })
            .unzip()
    }

    // -----------------------------------------------------------------------
    // Settings -> Workspace -> AI Providers CRUD (R5, R9)
    // -----------------------------------------------------------------------

    /// Runs an intent only when no unsaved provider input would be lost. A dirty
    /// editor keeps the first intent and all of its input/focus until answered.
    pub(super) fn request_ai_provider_editor_leave(
        &mut self,
        intent: AiProviderLeaveIntent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ai_provider_form_save_pending() {
            return false;
        }
        let Some(editor) = self.ai_provider_editor.as_ref() else {
            return true;
        };
        if editor.is_dirty(cx) {
            if self.ai_provider_leave.is_none() {
                self.ai_provider_leave = Some(intent);
            }
            cx.notify();
            return false;
        }
        self.reset_ai_provider_reveal(cx);
        true
    }

    fn perform_ai_provider_leave_intent(
        &mut self,
        intent: AiProviderLeaveIntent,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match intent {
            AiProviderLeaveIntent::Cancel => self.close_ai_provider_editor(cx),
            AiProviderLeaveIntent::Add => self.open_new_ai_provider(cx),
            AiProviderLeaveIntent::Edit(id) => self.open_edit_ai_provider(id, cx),
            AiProviderLeaveIntent::SettingsCategory(category) => {
                self.settings_select_category(category, cx);
            }
            AiProviderLeaveIntent::SettingsItem(category, index) => {
                self.settings_select_item(category, index, cx);
            }
            AiProviderLeaveIntent::SettingsStepCategory(delta) => {
                self.settings_step_category(delta, cx);
            }
            AiProviderLeaveIntent::SettingsStepItem(delta) => {
                self.settings_step_item(delta, cx);
            }
            AiProviderLeaveIntent::SettingsSearch(item) => {
                if let Some(window) = window {
                    self.choose_settings_result_now(item, window, cx);
                }
            }
            AiProviderLeaveIntent::Destination(destination) => {
                if let Some(window) = window {
                    self.select(destination, window, cx);
                }
            }
            AiProviderLeaveIntent::ActivateSession(id) => {
                if let Some(window) = window {
                    self.activate_in(id, window, cx);
                }
            }
        }
    }

    pub(super) fn remember_ai_provider_editor_focus(&mut self, window: &Window, cx: &App) {
        let Some(editor) = self.ai_provider_editor.as_ref() else {
            return;
        };
        for field in [
            &editor.name,
            &editor.base_url,
            &editor.model,
            &editor.api_key,
        ] {
            let field = field.read(cx);
            if field.focus_handle().is_focused(window) {
                self.ai_provider_last_focus = Some(field.focus_handle().clone());
                return;
            }
        }
    }

    fn close_ai_provider_editor(&mut self, cx: &mut Context<Self>) {
        self.reset_ai_provider_reveal(cx);
        self.ai_provider_editor = None;
        self.ai_provider_leave = None;
        self.ai_provider_last_focus = None;
        cx.notify();
    }

    pub(super) fn reset_ai_provider_reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(field) = self
            .ai_provider_editor
            .as_ref()
            .map(|editor| editor.api_key.clone())
        {
            field.update(cx, |field, cx| field.reset_reveal(cx));
        }
    }

    fn keep_ai_provider_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_provider_leave = None;
        if let Some(focus) = self.ai_provider_last_focus.clone() {
            window.focus(&focus);
        }
        cx.notify();
    }

    fn discard_ai_provider_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        let Some(intent) = self.ai_provider_leave.take() else {
            return;
        };
        self.close_ai_provider_editor(cx);
        self.perform_ai_provider_leave_intent(intent, Some(window), cx);
    }

    /// Navigates directly to Settings -> Workspace -> AI Providers.
    pub fn open_ai_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.tool = None;
        self.settings_nav
            .select_item(super::settings::Item::AiProviders);
        self.settings_reveal_item(
            super::settings::Category::Workspace,
            super::settings::Item::AiProviders,
        );
        self.workspace.select(Destination::Settings);
        cx.notify();
    }

    /// Opens the new AI provider form in Settings.
    pub fn open_new_ai_provider(&mut self, cx: &mut Context<Self>) {
        if !self.request_ai_provider_editor_leave(AiProviderLeaveIntent::Add, cx) {
            return;
        }
        let strings = copy::ai_for(self.workspace.locale());
        let name = cx.new(|cx| TextField::new(strings.field_name_placeholder, cx));
        let base_url = cx.new(|cx| {
            TextField::with_text(
                strings.field_base_url_placeholder,
                "https://api.openai.com/v1",
                cx,
            )
        });
        let model = cx.new(|cx| TextField::new(strings.field_model_placeholder, cx));
        let api_key = cx.new(|cx| {
            let mut field = TextField::new(strings.field_api_key_placeholder, cx);
            field.set_masked(true, cx);
            field.set_revealable(true, cx);
            field
        });
        TextField::wire_tab_ring(
            &[
                name.clone(),
                base_url.clone(),
                model.clone(),
                api_key.clone(),
            ],
            cx,
        );
        cx.observe(&base_url, |_, _, cx| cx.notify()).detach();
        self.ai_provider_delete = None;
        self.ai_provider_leave = None;
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            id: None,
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            name,
            protocol: AiProtocol::OpenAiCompatible,
            base_url,
            model,
            api_key,
            clear_api_key: false,
            allow_insecure_http: false,
            original: AiProviderOriginal {
                name: String::new(),
                protocol: AiProtocol::OpenAiCompatible,
                base_url: "https://api.openai.com/v1".to_owned(),
                model: String::new(),
                clear_api_key: false,
                allow_insecure_http: false,
            },
            name_problem: None,
            base_url_problem: None,
            model_problem: None,
            problem: None,
        });
        cx.notify();
    }

    /// Opens the edit form for an existing AI provider in Settings.
    pub fn open_edit_ai_provider(&mut self, id: AiProviderId, cx: &mut Context<Self>) {
        if !self.request_ai_provider_editor_leave(AiProviderLeaveIntent::Edit(id), cx) {
            return;
        }
        let Some(provider) = self.ai_providers.get(id).cloned() else {
            return;
        };
        let strings = copy::ai_for(self.workspace.locale());
        let name =
            cx.new(|cx| TextField::with_text(strings.field_name_placeholder, provider.name(), cx));
        let base_url = cx.new(|cx| {
            TextField::with_text(strings.field_base_url_placeholder, provider.base_url(), cx)
        });
        let model = cx
            .new(|cx| TextField::with_text(strings.field_model_placeholder, provider.model(), cx));
        let api_key = cx.new(|cx| {
            let mut field = TextField::new(strings.field_api_key_placeholder, cx);
            field.set_masked(true, cx);
            field.set_revealable(true, cx);
            field
        });
        TextField::wire_tab_ring(
            &[
                name.clone(),
                base_url.clone(),
                model.clone(),
                api_key.clone(),
            ],
            cx,
        );
        cx.observe(&base_url, |_, _, cx| cx.notify()).detach();
        self.ai_provider_delete = None;
        self.ai_provider_leave = None;
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            id: Some(id),
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            name,
            protocol: provider.protocol(),
            base_url,
            model,
            api_key,
            clear_api_key: false,
            allow_insecure_http: provider.allow_insecure_http(),
            original: AiProviderOriginal {
                name: provider.name().to_owned(),
                protocol: provider.protocol(),
                base_url: provider.base_url().to_owned(),
                model: provider.model().to_owned(),
                clear_api_key: false,
                allow_insecure_http: provider.allow_insecure_http(),
            },
            name_problem: None,
            base_url_problem: None,
            model_problem: None,
            problem: None,
        });
        cx.notify();
    }

    fn report_ai_provider_field_problem(
        &mut self,
        problem: shellune_core::AiProviderProblem,
        cx: &mut Context<Self>,
    ) {
        let message = AiProviderSaveError::Problem(problem.clone()).text(self.workspace.locale());
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.name_problem = None;
            editor.base_url_problem = None;
            editor.model_problem = None;
            editor.problem = None;
            let field = match problem {
                shellune_core::AiProviderProblem::EmptyName
                | shellune_core::AiProviderProblem::NameTooLong { .. }
                | shellune_core::AiProviderProblem::ControlCharacterInName => {
                    editor.name_problem = Some(message);
                    editor.name.clone()
                }
                shellune_core::AiProviderProblem::EmptyBaseUrl
                | shellune_core::AiProviderProblem::BaseUrlTooLong { .. }
                | shellune_core::AiProviderProblem::InvalidBaseUrl
                | shellune_core::AiProviderProblem::InsecureHttpNotConfirmed { .. } => {
                    editor.base_url_problem = Some(message);
                    editor.base_url.clone()
                }
                shellune_core::AiProviderProblem::EmptyModel
                | shellune_core::AiProviderProblem::ModelTooLong { .. }
                | shellune_core::AiProviderProblem::ControlCharacterInModel => {
                    editor.model_problem = Some(message);
                    editor.model.clone()
                }
                shellune_core::AiProviderProblem::Unknown { .. } => {
                    editor.problem = Some(message);
                    editor.name.clone()
                }
            };
            field.update(cx, |field, cx| field.set_invalid(true, cx));
        }
        cx.notify();
    }

    /// Validates and saves the active AI provider form, storing any API key in
    /// the encrypted `VaultStore` first before committing `ai_providers.json` (R5).
    pub fn save_ai_provider_editor(&mut self, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.name_problem = None;
            editor.base_url_problem = None;
            editor.model_problem = None;
            editor.problem = None;
            for field in [&editor.name, &editor.base_url, &editor.model] {
                field.update(cx, |field, cx| field.set_invalid(false, cx));
            }
        }
        let Some(editor) = self.ai_provider_editor.as_ref() else {
            return;
        };
        let id = editor.id;
        let name = editor.name.read(cx).text().to_owned();
        let protocol = editor.protocol;
        let base_url = editor.base_url.read(cx).text().to_owned();
        let model = editor.model.read(cx).text().to_owned();
        let raw_key = editor.api_key.read(cx).text().trim().to_owned();
        let clear_key = editor.clear_api_key;
        // Automatically clear stale insecure-HTTP confirmation when saving an
        // https:// or loopback http:// URL so a future non-loopback http:// URL
        // must be explicitly re-confirmed (R5).
        let allow_insecure_http = if ai_requires_insecure_http_confirmation(&base_url).is_some() {
            editor.allow_insecure_http
        } else {
            false
        };
        let locale = self.workspace.locale();

        let existing_has_key = id
            .and_then(|existing| self.ai_providers.get(existing))
            .is_some_and(AiProviderConfig::has_api_key);
        let has_api_key = if !raw_key.is_empty() {
            true
        } else if clear_key {
            false
        } else {
            existing_has_key
        };

        // Validate against a clone first so `ai_providers.json` is never written
        // ahead of the encrypted Vault update (R5). Keep `base_book` so any
        // concurrent sync/import or edits to other providers are preserved via
        // 3-way rebase when committing after the async Vault write finishes.
        let base_book = self.ai_providers.book().clone();
        let mut next = base_book.clone();
        let validated = match id {
            Some(existing) => next
                .update(
                    existing,
                    name,
                    protocol,
                    base_url,
                    model,
                    allow_insecure_http,
                    has_api_key,
                )
                .map(|()| existing),
            None => next.create(
                name,
                protocol,
                base_url,
                model,
                allow_insecure_http,
                has_api_key,
            ),
        };

        let saved_id = match validated {
            Ok(saved_id) => saved_id,
            Err(problem) => {
                self.report_ai_provider_field_problem(problem, cx);
                return;
            }
        };

        if !self.ai_providers.can_write() {
            if let Err(error) = self.ai_providers.commit_book(next) {
                self.report_ai_provider_form_error(error.text(locale), cx);
            }
            cx.notify();
            return;
        }

        let form = super::security::AiProviderFormSave {
            id: saved_id,
            editing: id,
            base_book,
            next_book: next,
        };
        self.ai_provider_save_generation = self
            .ai_provider_editor
            .as_ref()
            .map(|editor| (editor.generation, editor.id));
        if !raw_key.is_empty() {
            if let Some(editor) = self.ai_provider_editor.as_mut() {
                editor.problem = None;
            }
            self.begin_ai_provider_vault_save(form, Some(SecretString::new(raw_key)), cx);
        } else if clear_key {
            if let Some(editor) = self.ai_provider_editor.as_mut() {
                editor.problem = None;
            }
            self.begin_ai_provider_vault_save(form, None, cx);
        } else if let Err(message) = self.finish_ai_provider_form_save(form, cx) {
            self.report_ai_provider_form_error(message, cx);
        }
        cx.notify();
    }

    /// Commits `ai_providers.json` after any required Vault API key write has
    /// completed (or immediately when the edit carries no Vault key change).
    ///
    /// Rebases the single-provider change onto the live `self.ai_providers.book()`
    /// if sync, backup import, or edits to other providers updated the book while
    /// the Vault write or unlock was in flight (R4, R5).
    pub(super) fn finish_ai_provider_form_save(
        &mut self,
        form: super::security::AiProviderFormSave,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let locale = self.workspace.locale();
        let save_generation = self.ai_provider_save_generation.take();
        let to_commit = if self.ai_providers.book() == &form.base_book {
            form.next_book
        } else {
            let base = shellune_storage::LocalState {
                ai_providers: form.base_book,
                ..Default::default()
            };
            let ours = shellune_storage::LocalState {
                ai_providers: form.next_book,
                ..Default::default()
            };
            let theirs = shellune_storage::LocalState {
                ai_providers: self.ai_providers.book().clone(),
                ..Default::default()
            };
            let (merged, dropped) = shellune_storage::rebase_state(
                &base,
                &ours,
                &theirs,
                shellune_storage::Touched {
                    ai_providers: true,
                    ..Default::default()
                },
            );
            if !dropped.is_empty() {
                return Err(AiProviderSaveError::Problem(
                    shellune_core::AiProviderProblem::Unknown { id: form.id },
                )
                .text(locale));
            }
            merged.ai_providers
        };
        let result = match self.ai_providers.commit_book(to_commit) {
            Ok(()) => {
                self.note_data_changed(cx);
                if self.ai_provider_editor.as_ref().is_some_and(|editor| {
                    Some((editor.generation, editor.id)) == save_generation
                        && editor.id == form.editing
                }) {
                    self.close_ai_provider_editor(cx);
                }
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_provider_saved,
                    None,
                    cx,
                );
                Ok(())
            }
            Err(error) => Err(error.text(locale)),
        };
        cx.notify();
        result
    }

    /// Sets the default AI provider in Settings (R5).
    pub fn set_default_ai_provider(&mut self, id: AiProviderId, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.ai_providers.set_default(Some(id)) {
            Ok(()) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_provider_saved,
                    None,
                    cx,
                );
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Deletes an AI provider and removes its API key from the Vault (R5).
    pub fn delete_ai_provider(&mut self, id: AiProviderId, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.ai_providers.remove(id) {
            Ok(Some(removed)) => {
                if removed.has_api_key() {
                    self.ai_secret_queue(id, None, cx);
                }
                if self.ai_panel.selected_provider == Some(id) {
                    self.ai_panel.selected_provider = None;
                }
                self.ai_provider_delete = None;
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_provider_deleted,
                    None,
                    cx,
                );
            }
            Ok(None) => {
                self.ai_provider_delete = None;
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Renders the `Settings -> Workspace -> AI providers` page (R5, R9).
    pub(super) fn settings_ai_providers_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());

        let mut card = components::card(metrics)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.card.ai-providers".to_owned());

        // Top action row: Add provider + Clear all local history.
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                components::compact_button_with_state(
                    strings.add_provider,
                    Variant::Primary,
                    if self.ai_providers.can_write() {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .id("settings.ai.add")
                .debug_selector(|| "settings.ai.add".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if this.ai_providers.can_write() {
                        this.open_new_ai_provider(cx);
                    }
                })),
            );
        if !self.ai_history.is_empty() {
            actions = actions.child(
                components::compact_button(strings.clear_all_history, Variant::Ghost, metrics)
                    .id("settings.ai.clear_history")
                    .debug_selector(|| "settings.ai.clear_history".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_clear_all_history(cx);
                    })),
            );
        }
        card = card.child(actions);

        if let Some(problem) = self.ai_providers.read_problem() {
            card = card.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.read_error".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(format!("{} ({problem})", strings.providers_read_error)),
                    ),
            );
        }

        if let Some(problem) = self.ai_providers.write_problem() {
            card = card.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.write_error".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(problem.to_owned())),
                    ),
            );
        }

        // Provider editor form when open.
        if let Some(editor) = self.ai_provider_editor.as_ref() {
            card = card.child(self.render_ai_provider_editor(editor, cx));
        }

        // Configured providers list.
        if self.ai_providers.providers().is_empty() {
            card = card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .debug_selector(|| "settings.ai.empty".to_owned())
                    .child(strings.no_providers),
            );
        } else {
            let default_id = self.ai_providers.default_provider_id();
            for (idx, provider) in self.ai_providers.providers().iter().enumerate() {
                let id = provider.id();
                let is_default = default_id == Some(id);
                let protocol_label = match provider.protocol() {
                    AiProtocol::OpenAiCompatible => strings.protocol_openai,
                    AiProtocol::OpenAiResponses => strings.protocol_openai_responses,
                    AiProtocol::Anthropic => strings.protocol_anthropic,
                };
                let mut row = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .p(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::RAISED))
                    .debug_selector(move || format!("settings.ai.provider.{idx}"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(metrics.label_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(provider.name().to_owned())),
                            )
                            .child(components::tag(protocol_label, metrics))
                            .when(is_default, |r| {
                                r.child(components::chip(
                                    strings.default_badge,
                                    Tone::Positive,
                                    metrics,
                                ))
                            })
                            .child(components::chip(
                                if provider.has_api_key() {
                                    strings.key_stored_badge
                                } else {
                                    strings.key_none_badge
                                },
                                if provider.has_api_key() {
                                    Tone::Info
                                } else {
                                    Tone::Neutral
                                },
                                metrics,
                            ))
                            .when(provider.uses_insecure_remote_http(), |r| {
                                r.child(components::chip(
                                    strings.insecure_http_badge,
                                    Tone::Warning,
                                    metrics,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(format!(
                                "{} · {}",
                                provider.model(),
                                provider.base_url()
                            ))),
                    );

                let mut btn_row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .pt(metrics.scale(spacing::HALF));

                if !is_default {
                    btn_row = btn_row.child(
                        components::compact_button(strings.set_default, Variant::Ghost, metrics)
                            .id(("settings.ai.default", idx))
                            .debug_selector(move || format!("settings.ai.default.{idx}"))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.set_default_ai_provider(id, cx);
                            })),
                    );
                }
                btn_row = btn_row.child(
                    components::compact_button(strings.edit_provider, Variant::Ghost, metrics)
                        .id(("settings.ai.edit", idx))
                        .debug_selector(move || format!("settings.ai.edit.{idx}"))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.open_edit_ai_provider(id, cx);
                        })),
                );
                if self.ai_provider_delete == Some(id) {
                    btn_row = btn_row
                        .child(
                            components::compact_button(
                                strings.delete_provider_confirm,
                                Variant::Danger,
                                metrics,
                            )
                            .id(("settings.ai.delete.confirm", idx))
                            .debug_selector(move || format!("settings.ai.delete.confirm.{idx}"))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.delete_ai_provider(id, cx);
                                },
                            )),
                        )
                        .child(
                            components::compact_button(strings.cancel, Variant::Ghost, metrics)
                                .id(("settings.ai.delete.cancel", idx))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.ai_provider_delete = None;
                                    cx.notify();
                                })),
                        );
                } else {
                    btn_row = btn_row.child(
                        components::compact_button(
                            strings.delete_provider,
                            Variant::Danger,
                            metrics,
                        )
                        .id(("settings.ai.delete", idx))
                        .debug_selector(move || format!("settings.ai.delete.{idx}"))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.ai_provider_delete = Some(id);
                                cx.notify();
                            },
                        )),
                    );
                }
                row = row.child(btn_row);
                card = card.child(row);
            }
        }

        card
    }

    fn render_ai_provider_editor(&self, editor: &AiProviderEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let current_url = editor.base_url.read(cx).text().to_owned();
        let needs_http_confirm = ai_requires_insecure_http_confirmation(&current_url).is_some();
        let save_pending = self.ai_provider_form_save_pending();
        let is_editing_with_key = editor
            .id
            .and_then(|id| self.ai_providers.get(id))
            .is_some_and(AiProviderConfig::has_api_key);

        let protocol_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                components::compact_button(
                    strings.protocol_openai,
                    if editor.protocol == AiProtocol::OpenAiCompatible {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.openai")
                .debug_selector(|| "settings.ai.protocol.openai".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(editor) = this.ai_provider_editor.as_mut() {
                            editor.protocol = AiProtocol::OpenAiCompatible;
                            cx.notify();
                        }
                    }))
                }),
            )
            .child(
                components::compact_button(
                    strings.protocol_openai_responses,
                    if editor.protocol == AiProtocol::OpenAiResponses {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.responses")
                .debug_selector(|| "settings.ai.protocol.responses".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(editor) = this.ai_provider_editor.as_mut() {
                            editor.protocol = AiProtocol::OpenAiResponses;
                            cx.notify();
                        }
                    }))
                }),
            )
            .child(
                components::compact_button(
                    strings.protocol_anthropic,
                    if editor.protocol == AiProtocol::Anthropic {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.anthropic")
                .debug_selector(|| "settings.ai.protocol.anthropic".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(editor) = this.ai_provider_editor.as_mut() {
                            editor.protocol = AiProtocol::Anthropic;
                            cx.notify();
                        }
                    }))
                }),
            );

        let name_control = if save_pending {
            ai_read_only_field(
                editor.name.read(cx).text().to_owned(),
                "settings.ai.editor.name.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.name.clone().into_any_element()
        };
        let base_url_control = if save_pending {
            ai_read_only_field(
                editor.base_url.read(cx).text().to_owned(),
                "settings.ai.editor.base_url.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.base_url.clone().into_any_element()
        };
        let model_control = if save_pending {
            ai_read_only_field(
                editor.model.read(cx).text().to_owned(),
                "settings.ai.editor.model.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.model.clone().into_any_element()
        };
        let api_key_control = if save_pending {
            let key = editor.api_key.read(cx).text();
            let masked = if key.is_empty() {
                String::new()
            } else {
                "•".repeat(key.chars().count())
            };
            ai_read_only_field(masked, "settings.ai.editor.api_key.disabled", metrics)
                .into_any_element()
        } else {
            editor.api_key.clone().into_any_element()
        };

        let mut form = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::ACCENT))
            .bg(theme::swatch(palette::CANVAS))
            .debug_selector(|| "settings.ai.editor".to_owned())
            .child(components::field_row(strings.field_name, metrics).child(name_control))
            .children(ai_inline_problem(
                "settings.ai.editor.name.problem",
                editor.name_problem.as_deref(),
                metrics,
            ))
            .child(components::field_row(strings.field_protocol, metrics).child(protocol_row))
            .child(components::field_row(strings.field_base_url, metrics).child(base_url_control))
            .children(ai_inline_problem(
                "settings.ai.editor.base_url.problem",
                editor.base_url_problem.as_deref(),
                metrics,
            ))
            .child(components::field_row(strings.field_model, metrics).child(model_control))
            .children(ai_inline_problem(
                "settings.ai.editor.model.problem",
                editor.model_problem.as_deref(),
                metrics,
            ))
            .child(components::field_row(strings.field_api_key, metrics).child(api_key_control));

        form = form
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .debug_selector(|| "settings.ai.key.help".to_owned())
                    .child(strings.api_key_help),
            )
            .when(editor.protocol == AiProtocol::OpenAiResponses, |form| {
                form.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .whitespace_normal()
                        .debug_selector(|| "settings.ai.responses.help".to_owned())
                        .child(strings.protocol_responses_hint),
                )
            });

        if is_editing_with_key {
            let checked = editor.clear_api_key;
            form = form.child(
                div()
                    .id("settings.ai.clear_key")
                    .debug_selector(|| "settings.ai.clear_key".to_owned())
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .when(!save_pending, |row| {
                        row.on_click(cx.listener(|this, _event, _window, cx| {
                            if let Some(editor) = this.ai_provider_editor.as_mut() {
                                editor.clear_api_key = !editor.clear_api_key;
                                cx.notify();
                            }
                        }))
                    })
                    .child(components::checkbox_box(checked, metrics))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(strings.clear_api_key),
                    ),
            );
        }

        // R5: Non-loopback plaintext http:// risk warning + explicit confirmation checkbox.
        if needs_http_confirm {
            let checked = editor.allow_insecure_http;
            form = form.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "settings.ai.insecure_http_banner".to_owned())
                    .child(
                        div()
                            .id("settings.ai.insecure_http_confirm")
                            .debug_selector(|| "settings.ai.insecure_http_confirm".to_owned())
                            .flex()
                            .items_start()
                            .gap(metrics.scale(spacing::TIGHT))
                            .w_full()
                            .min_w_0()
                            .cursor_pointer()
                            .when(!save_pending, |row| {
                                row.on_click(cx.listener(|this, _event, _window, cx| {
                                    if let Some(editor) = this.ai_provider_editor.as_mut() {
                                        editor.allow_insecure_http = !editor.allow_insecure_http;
                                        cx.notify();
                                    }
                                }))
                            })
                            .child(components::checkbox_box(checked, metrics))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(strings.insecure_http_confirm),
                            ),
                    ),
            );
        }

        if self.ai_provider_leave.is_some() {
            form = form.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "settings.ai.editor.discard_guard".to_owned())
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.provider_discard_prompt),
                    )
                    .child(
                        components::compact_button(
                            strings.provider_keep_editing,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("settings.ai.editor.keep")
                        .debug_selector(|| "settings.ai.editor.keep".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.keep_ai_provider_editor(window, cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            strings.provider_discard_confirm,
                            Variant::Danger,
                            metrics,
                        )
                        .id("settings.ai.editor.discard")
                        .debug_selector(|| "settings.ai.editor.discard".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.discard_ai_provider_editor(window, cx);
                            },
                        )),
                    ),
            );
        }

        if let Some(problem) = editor.problem.as_ref() {
            form = form.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.editor.problem".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(problem.clone())),
                    ),
            );
        }

        form.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button_with_state(
                        strings.cancel,
                        Variant::Ghost,
                        if save_pending {
                            ControlState::Disabled
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .id("settings.ai.editor.cancel")
                    .debug_selector(|| "settings.ai.editor.cancel".to_owned())
                    .when(!save_pending, |button| {
                        button.on_click(cx.listener(|this, _event, window, cx| {
                            this.remember_ai_provider_editor_focus(window, cx);
                            if this
                                .request_ai_provider_editor_leave(AiProviderLeaveIntent::Cancel, cx)
                            {
                                this.close_ai_provider_editor(cx);
                            }
                        }))
                    }),
                )
                .child(
                    components::compact_button_with_state(
                        if save_pending {
                            strings.saving_provider
                        } else {
                            strings.save_provider
                        },
                        Variant::Primary,
                        if save_pending {
                            ControlState::Disabled
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .id("settings.ai.editor.save")
                    .debug_selector(|| "settings.ai.editor.save".to_owned())
                    .when(!save_pending, |button| {
                        button.on_click(cx.listener(|this, _event, window, cx| {
                            this.remember_ai_provider_editor_focus(window, cx);
                            this.save_ai_provider_editor(cx);
                        }))
                    }),
                )
                .when(save_pending, |row| {
                    row.child(
                        div()
                            .debug_selector(|| "settings.ai.editor.saving".to_owned())
                            .child(components::loading_indicator(metrics)),
                    )
                }),
        )
    }

    /// Opens the provider editor for a static capture without contacting a provider.
    #[cfg(feature = "ui-capture")]
    pub fn capture_ai_provider_editor(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.capture_settings_page(crate::app::view::settings::Item::AiProviders, cx);
        let id = self
            .ai_providers
            .default_provider()
            .map(AiProviderConfig::id)
            .ok_or_else(|| "the AI provider fixture is empty".to_owned())?;
        self.open_edit_ai_provider(id, cx);
        Ok(())
    }

    /// Opens the AI on one static conversation state without contacting a provider.
    ///
    /// The surface is the one a person gets here: the dialog away from a session, the
    /// side panel beside one. A side panel's conversation is its session's, so the
    /// stored global turn is copied into it in memory. The scrolled-up state holds a
    /// frozen partial reply with no request behind it, read from the transcript's top.
    #[cfg(feature = "ui-capture")]
    pub fn capture_ai_state(
        &mut self,
        state: crate::app::ai::AiCaptureState,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use crate::app::ai::AiCaptureState as State;

        self.open_ai_panel(cx);
        let conversation = self.ai_conversation_id();
        if conversation != "global" && self.ai_history.get(&conversation).is_none() {
            let messages = self
                .ai_history
                .get("global")
                .map(|stored| stored.messages.clone())
                .unwrap_or_default();
            for message in messages {
                self.ai_history
                    .push_message(conversation.clone(), None, message);
            }
        }
        let last_question = self
            .ai_history
            .get(&conversation)
            .and_then(|stored| {
                stored
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == AiMessageRole::User)
                    .map(|message| message.content.clone())
            })
            .ok_or_else(|| "the AI fixture has no question".to_owned())?;
        match state {
            State::Conversation => {}
            State::Failure => {
                self.ai_panel.last_request = Some(AiLastRequest {
                    conversation_id: conversation,
                    prompt: last_question,
                    chips: ExplicitContext::new(),
                    failure: Some(
                        "fixture: the provider answered HTTP 503 (service unavailable); \
                         no request was sent"
                            .to_owned(),
                    ),
                });
                self.ai_panel.retryable = true;
            }
            State::ScrolledUp => {
                let provider_id = self
                    .ai_providers
                    .default_provider_id()
                    .ok_or_else(|| "the AI provider fixture is empty".to_owned())?;
                self.ai_panel.stream = Some(AiStreamState {
                    request_id: 0,
                    cancel: Arc::new(AtomicBool::new(false)),
                    conversation_id: conversation,
                    provider_id,
                    partial: "Static fixture text standing for a reply that is still \
                              arriving: compare the upstream timeout with the gateway's \
                              before changing the retry policy, then"
                        .to_owned(),
                });
                // Read from the top, as a reader's wheel leaves it: a fresh handle at
                // offset zero has no pending jump to the end, and the reader no
                // longer follows the reply, which is marked as unseen.
                self.ai_panel.scroll = gpui::ScrollHandle::new();
                self.ai_panel.last_scroll_offset = px(0.0);
                self.ai_panel.follow_bottom = false;
                self.ai_panel.unread_while_scrolled = true;
            }
        }
        cx.notify();
        Ok(())
    }

    /// Whether the requested static AI conversation state is what the surface draws.
    #[cfg(feature = "ui-capture")]
    pub fn capture_ai_state_ready(
        &self,
        state: crate::app::ai::AiCaptureState,
        side_panel: bool,
        min_messages: usize,
    ) -> Result<(), String> {
        use crate::app::ai::AiCaptureState as State;

        if side_panel {
            if self.session_side_panel != Some(super::SessionSidePanel::Ai) {
                return Err("the AI side panel is not open".to_owned());
            }
        } else if self.capture_overlay() != Some("ai") {
            return Err("the AI dialog is not open".to_owned());
        }
        let conversation = self.ai_conversation_id();
        let stored = self
            .ai_history
            .get(&conversation)
            .map_or(0, |stored| stored.messages.len());
        if stored < min_messages {
            return Err(format!(
                "the AI conversation holds {stored} messages, not {min_messages}"
            ));
        }
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        match state {
            State::Conversation => {
                if self.ai_panel.is_streaming() {
                    return Err("the static AI fixture unexpectedly has a reply".to_owned());
                }
                if self.ai_panel.way_down(&conversation, slack).is_some() {
                    return Err("the transcript has not reached its end".to_owned());
                }
            }
            State::Failure => {
                if self.ai_panel.retry_for(&conversation).is_none() {
                    return Err("the failed turn does not offer Retry".to_owned());
                }
            }
            State::ScrolledUp => {
                if self.ai_panel.partial_for(&conversation).is_none() {
                    return Err("the frozen partial reply is not shown".to_owned());
                }
                if self.ai_panel.scroll.max_offset().height <= px(0.0) {
                    return Err("the transcript does not overflow".to_owned());
                }
                if self.ai_panel.scroll.offset().y != px(0.0) {
                    return Err("the transcript is not at its top yet".to_owned());
                }
                if self.ai_panel.way_down(&conversation, slack) != Some(true) {
                    return Err("the way back down does not mark unseen text".to_owned());
                }
            }
        }
        Ok(())
    }

    /// Whether the requested AI fixture is the state the panel or editor renders.
    #[cfg(feature = "ui-capture")]
    pub fn capture_ai_ready(&self, messages: Option<usize>, cx: &App) -> Result<(), String> {
        if let Some(expected) = messages {
            if self.capture_overlay() != Some("ai") {
                return Err("the AI dialog is not open".to_owned());
            }
            let actual = self
                .ai_history
                .get("global")
                .map_or(0, |conversation| conversation.messages.len());
            if actual != expected {
                return Err(format!(
                    "the AI conversation holds {actual} messages, not {expected}"
                ));
            }
            if self.ai_panel.is_streaming() {
                return Err("the static AI fixture unexpectedly has a live stream".to_owned());
            }
            return Ok(());
        }
        if self.settings_page_id() != ("workspace", "ai-providers") {
            return Err("the AI provider settings page is not open".to_owned());
        }
        let editor = self
            .ai_provider_editor
            .as_ref()
            .ok_or_else(|| "no AI provider editor is open".to_owned())?;
        if editor.name.read(cx).text().is_empty() {
            return Err("the AI provider editor did not load its fixture".to_owned());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn ai_providers_book_for_test(&self) -> &shellune_core::AiProviderBook {
        self.ai_providers.book()
    }

    #[cfg(test)]
    pub(crate) fn ai_context_for_test(&self) -> &shellune_ai::ExplicitContext {
        &self.ai_panel.context
    }

    #[cfg(test)]
    pub(crate) fn ai_is_streaming_for_test(&self) -> bool {
        self.ai_panel.is_streaming()
    }

    #[cfg(test)]
    pub(crate) fn ai_history_messages_for_test(
        &self,
        conversation_id: &str,
    ) -> Vec<AiHistoryMessage> {
        self.ai_history
            .get(conversation_id)
            .map(|conv| conv.messages.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_ai_prompt_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            area.update(cx, |area, cx| area.replace_all(text, cx));
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_ai_provider_form_for_test(
        &mut self,
        name: &str,
        protocol: AiProtocol,
        base_url: &str,
        model: &str,
        api_key: &str,
        cx: &mut Context<Self>,
    ) {
        if self.ai_provider_editor.is_none() {
            self.open_new_ai_provider(cx);
        }
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.protocol = protocol;
            editor.name.update(cx, |f, cx| f.set_text(name, cx));
            editor.base_url.update(cx, |f, cx| f.set_text(base_url, cx));
            editor.model.update(cx, |f, cx| f.set_text(model, cx));
            editor.api_key.update(cx, |f, cx| f.set_text(api_key, cx));
            editor.problem = None;
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_dirty_for_test(&self, cx: &App) -> bool {
        self.ai_provider_editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx))
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_leave_pending_for_test(&self) -> bool {
        self.ai_provider_leave.is_some()
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_protocol_for_test(&self) -> Option<AiProtocol> {
        self.ai_provider_editor
            .as_ref()
            .map(|editor| editor.protocol)
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_id_for_test(&self) -> Option<Option<AiProviderId>> {
        self.ai_provider_editor.as_ref().map(|editor| editor.id)
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_generation_for_test(&self) -> Option<u64> {
        self.ai_provider_editor
            .as_ref()
            .map(|editor| editor.generation)
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_values_for_test(
        &self,
        cx: &App,
    ) -> Option<(String, String, String)> {
        self.ai_provider_editor.as_ref().map(|editor| {
            (
                editor.name.read(cx).text().to_owned(),
                editor.base_url.read(cx).text().to_owned(),
                editor.model.read(cx).text().to_owned(),
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_key_focused_for_test(&self, window: &Window, cx: &App) -> bool {
        self.ai_provider_editor
            .as_ref()
            .is_some_and(|editor| editor.api_key.read(cx).focus_handle().is_focused(window))
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_name_for_test(&self, cx: &App) -> Option<String> {
        self.ai_provider_editor
            .as_ref()
            .map(|editor| editor.name.read(cx).text().to_owned())
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_key_revealed_for_test(&self, cx: &App) -> bool {
        self.ai_provider_editor
            .as_ref()
            .is_some_and(|editor| editor.api_key.read(cx).is_revealed())
    }

    #[cfg(test)]
    pub(crate) fn focus_ai_provider_key_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(field) = self
            .ai_provider_editor
            .as_ref()
            .map(|editor| editor.api_key.clone())
        {
            let focus = field.read(cx).focus_handle().clone();
            window.focus(&focus);
            self.ai_provider_last_focus = Some(focus);
        }
    }

    #[cfg(test)]
    pub(crate) fn reveal_ai_provider_key_for_test(&mut self, cx: &mut Context<Self>) {
        if let Some(field) = self
            .ai_provider_editor
            .as_ref()
            .map(|editor| editor.api_key.clone())
        {
            field.update(cx, |field, cx| field.toggle_reveal(cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn simulate_later_ai_provider_editor_for_test(&mut self) {
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.generation = self.next_ai_provider_generation;
            self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        }
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_editor_problem_for_test(&self) -> Option<String> {
        self.ai_provider_editor
            .as_ref()
            .and_then(|editor| editor.problem.clone())
    }

    /// Adds one message to a conversation's local history, for a test.
    #[cfg(test)]
    pub(crate) fn ai_push_history_for_test(
        &mut self,
        conversation_id: &str,
        role: AiMessageRole,
        content: &str,
        cx: &mut Context<Self>,
    ) {
        self.ai_history.push_message(
            conversation_id.to_owned(),
            None,
            AiHistoryMessage {
                role,
                content: content.to_owned(),
                created_unix: now_unix(),
                cancelled: false,
                context_labels: Vec::new(),
            },
        );
        cx.notify();
    }

    /// What is typed in the composer, for a test.
    #[cfg(test)]
    pub(crate) fn ai_prompt_text_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.ai_panel
            .prompt
            .as_ref()
            .map(|area| area.read(cx).text().to_owned())
    }

    /// Gives the composer the keyboard, for a test.
    #[cfg(test)]
    pub(crate) fn focus_ai_prompt_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            window.focus(area.read(cx).focus_handle());
        }
    }

    /// Whether "Clear chat" is waiting for its confirmation, for a test.
    #[cfg(test)]
    pub(crate) fn ai_pending_clear_for_test(&self) -> bool {
        self.ai_panel.pending_clear
    }

    /// Number of explicitly attached AI context chips, for a test.
    #[cfg(test)]
    pub(crate) fn ai_context_len_for_test(&self) -> usize {
        self.ai_panel.context.chips().len()
    }

    /// The panel's error and whether the last turn can be retried, for a test.
    #[cfg(test)]
    pub(crate) fn ai_retry_state_for_test(&self) -> (Option<String>, bool) {
        let failure = self
            .ai_panel
            .last_request
            .as_ref()
            .filter(|_| self.ai_panel.retryable)
            .and_then(|last| last.failure.clone());
        (
            self.ai_panel.error.clone().or(failure),
            self.ai_panel.retryable,
        )
    }

    /// The conversation the kept turn was asked in, for a test.
    #[cfg(test)]
    pub(crate) fn ai_last_request_conversation_for_test(&self) -> Option<String> {
        self.ai_panel
            .last_request
            .as_ref()
            .map(|last| last.conversation_id.clone())
    }

    /// What the panel on screen offers about the last turn: its banner text, whether
    /// it offers Retry and whether its composer offers Stop, for a test.
    #[cfg(test)]
    pub(crate) fn ai_turn_shown_for_test(&self) -> (Option<String>, bool, bool) {
        let conversation = self.ai_conversation_id();
        let retry = self.ai_panel.retry_for(&conversation);
        let text = self
            .ai_panel
            .start_error_for(&conversation)
            .map(str::to_owned)
            .or_else(|| {
                retry.map(|last| {
                    last.failure.clone().unwrap_or_else(|| {
                        copy::ai_for(self.workspace.locale())
                            .stopped_notice
                            .to_owned()
                    })
                })
            });
        let stop =
            self.ai_panel.is_streaming() && !self.ai_panel.streaming_elsewhere(&conversation);
        (text, retry.is_some(), stop)
    }

    /// Whether the composer, and whether the transcript, holds the keyboard, for a test.
    #[cfg(test)]
    pub(crate) fn ai_focus_for_test(&self, window: &Window, cx: &App) -> (bool, bool) {
        let composer = self
            .ai_panel
            .prompt
            .as_ref()
            .is_some_and(|area| area.read(cx).focus_handle().is_focused(window));
        let transcript = self
            .ai_panel
            .transcript_focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        (composer, transcript)
    }

    /// The transcript's offset, its furthest offset, whether it follows new text and
    /// whether it holds an unread mark, for a test.
    #[cfg(test)]
    pub(crate) fn ai_transcript_for_test(&self) -> (f32, f32, bool, bool) {
        (
            self.ai_panel.scroll.offset().y.into(),
            self.ai_panel.scroll.max_offset().height.into(),
            self.ai_panel.follow_bottom,
            self.ai_panel.unread_while_scrolled,
        )
    }

    /// Whether the transcript on screen offers the way back to its end, and whether it
    /// says text arrived unseen, as the last frame drew it, for a test. The test window
    /// keeps the bounds of an element it no longer draws, so they cannot say this.
    #[cfg(test)]
    pub(crate) fn ai_way_down_for_test(&self) -> Option<bool> {
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        self.ai_panel.way_down(&self.ai_conversation_id(), slack)
    }

    /// Whether the transcript on screen draws a streaming reply, for a test.
    #[cfg(test)]
    pub(crate) fn ai_streaming_shown_for_test(&self) -> bool {
        self.ai_panel
            .partial_for(&self.ai_conversation_id())
            .is_some()
    }

    /// The conversation the panel shows now, for a test.
    #[cfg(test)]
    pub(crate) fn ai_conversation_id_for_test(&self) -> String {
        self.ai_conversation_id()
    }

    /// The conversation a running reply belongs to and how much of it has arrived,
    /// for a test.
    #[cfg(test)]
    pub(crate) fn ai_stream_for_test(&self) -> Option<(String, usize)> {
        self.ai_panel
            .stream
            .as_ref()
            .map(|stream| (stream.conversation_id.clone(), stream.partial.len()))
    }

    /// The provider the panel sends to, for a test.
    #[cfg(test)]
    pub(crate) fn ai_active_provider_for_test(&self) -> Option<AiProviderId> {
        self.active_ai_provider().map(AiProviderConfig::id)
    }

    #[cfg(test)]
    pub(crate) fn ai_prompt_placeholder_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.ai_panel
            .prompt
            .as_ref()
            .map(|area| area.read(cx).placeholder().to_owned())
    }
}

fn ai_protocol_label(protocol: AiProtocol, locale: copy::Locale) -> &'static str {
    let strings = copy::ai_for(locale);
    match protocol {
        AiProtocol::OpenAiCompatible => strings.protocol_openai,
        AiProtocol::OpenAiResponses => strings.protocol_openai_responses,
        AiProtocol::Anthropic => strings.protocol_anthropic,
    }
}

fn ai_read_only_field(text: String, selector: &'static str, metrics: Metrics) -> Div {
    components::field_frame(ControlState::Disabled, metrics)
        .debug_selector(move || selector.to_owned())
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .child(SharedString::from(text)),
        )
}

fn ai_inline_problem(
    selector: &'static str,
    problem: Option<&str>,
    metrics: Metrics,
) -> Option<Div> {
    problem.map(|problem| {
        div()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(metrics.caption_size())
            .text_color(theme::Tone::Danger.text())
            .debug_selector(move || selector.to_owned())
            .child(SharedString::from(problem.to_owned()))
    })
}

/// The row a message sits in: a reply on the left, the user's words on the right.
fn ai_bubble_row(is_assistant: bool) -> Div {
    div()
        .flex()
        .w_full()
        .min_w_0()
        .when(is_assistant, |row| row.justify_start())
        .when(!is_assistant, |row| row.justify_end())
}

/// A message in the transcript: a reply takes the whole width on the panel's own
/// canvas with no card of its own, so its Markdown and code blocks get every pixel;
/// the user's own words keep a tinted bubble no wider than most of the width.
fn ai_bubble(is_assistant: bool, metrics: Metrics) -> Div {
    let bubble = div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE));
    if is_assistant {
        bubble.w_full().py(metrics.scale(spacing::HALF))
    } else {
        bubble
            .max_w(relative(AI_BUBBLE_SHARE))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::ACCENT_TINT))
    }
}

/// How long a command block ran, read at a glance: `850 ms`, `4.2 s`, `3 m 05 s`.
fn block_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1_000 {
        format!("{millis} ms")
    } else if millis < 60_000 {
        format!("{:.1} s", duration.as_secs_f64())
    } else {
        let secs = duration.as_secs();
        format!("{} m {:02} s", secs / 60, secs % 60)
    }
}
