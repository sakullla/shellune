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
use gpui::{Context, Div, FontWeight, SharedString, Window, div, px};

use shellune_ai::{
    AiClient, AiError, ChatMessage, ChatRequest, CommandBlockContext, ContextChip,
    HostMetadataContext, NoteContext, StreamEvent, StreamResponse,
};
use shellune_core::{
    AiProtocol, AiProviderConfig, AiProviderId, NoteId, SecretString,
    ai_requires_insecure_http_confirmation, extract_code_blocks,
};
use shellune_storage::{AiHistoryMessage, AiMessageRole};

use super::ShelluneView;
use super::notes::{AI_MODAL_WIDTH, SIDE_PANEL_WIDTH};
use super::shell::{ModalBehaviour, ModalContent, Tool};
use crate::app::ai::{AiProviderEditor, AiProviderSaveError, AiStreamState, AiVaultKeyError};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::nav::Destination;
use crate::app::notes::now_unix;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Maximum height of the AI prompt input box before scrolling, before zoom.
const AI_PROMPT_MAX_HEIGHT: f32 = 120.0;

/// Maximum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MAX_HEIGHT: f32 = 300.0;

/// Maximum height of a suggested command code block preview, before zoom.
const AI_CODE_MAX_HEIGHT: f32 = 140.0;

/// Maximum height of the append-to-note target picker before scrolling, before zoom.
const AI_APPEND_PICKER_MAX_HEIGHT: f32 = 140.0;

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
            self.ai_panel.block_picker_open = false;
            self.ai_panel.append_note_for = None;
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
        self.ensure_ai_prompt_field(cx);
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
        cx.notify();
    }

    /// Toggles the Built-in AI Assistant side panel in the active session (R5).
    pub fn toggle_ai_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        if self.session_side_panel == Some(super::SessionSidePanel::Ai) {
            self.session_side_panel = None;
            self.ai_panel.block_picker_open = false;
            self.ai_panel.append_note_for = None;
            cx.notify();
        } else {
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
        self.ai_panel.block_picker_open = false;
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
            self.ai_panel.error = None;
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
        self.ai_panel.prompt = Some(area);
    }

    /// Cancels an active streaming AI request immediately, preserving any partial
    /// text received so far in device-local history with `cancelled: true` (R1, R5).
    pub fn ai_cancel_stream(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.ai_panel.cancel_active() {
            if !active.partial.trim().is_empty() {
                self.ai_history.push_message(
                    active.conversation_id,
                    Some(active.provider_id),
                    AiHistoryMessage {
                        role: AiMessageRole::Assistant,
                        content: active.partial,
                        created_unix: now_unix(),
                        cancelled: true,
                    },
                );
            }
            cx.notify();
        }
    }

    /// Clears the current conversation's device-local history (R5).
    pub fn ai_clear_current_conversation(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        self.ai_history.clear_conversation(&conv_id);
        self.ai_panel.append_note_for = None;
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
        self.ai_panel.append_note_for = None;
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
        let Some(provider) = self.active_ai_provider().cloned() else {
            self.ai_panel.error = Some(
                copy::ai_for(self.workspace.locale())
                    .no_providers
                    .to_owned(),
            );
            cx.notify();
            return;
        };

        // Resolve API key from encrypted Vault if the provider uses one (R5).
        let api_key: Option<SecretString> = if provider.has_api_key() {
            match self.ai_api_key(provider.id()) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked) => {
                    let strings = copy::ai_for(self.workspace.locale());
                    self.ai_panel.error = Some(strings.vault_locked_body.to_owned());
                    self.security_begin(Vec::new(), cx);
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(super::security::SecurityPending::AiSecrets, cx);
                    self.ai_panel.error = Some(
                        copy::ai_for(self.workspace.locale())
                            .vault_locked_body
                            .to_owned(),
                    );
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    self.ai_panel.error = Some(reason);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };

        let conv_id = self.ai_conversation_id();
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

        // Take only the explicitly attached context chips for this turn (R6).
        let context = std::mem::take(&mut self.ai_panel.context);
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

        // Record the user message locally and clear the composer.
        self.ai_history.push_message(
            conv_id.clone(),
            Some(provider.id()),
            AiHistoryMessage {
                role: AiMessageRole::User,
                content: display_user_text,
                created_unix: now_unix(),
                cancelled: false,
            },
        );
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            area.update(cx, |area, cx| area.replace_all("", cx));
        }

        let request = ChatRequest::new(prompt_text)
            .with_history(history)
            .with_context(context);

        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id = self.ai_panel.next_request_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_panel.error = None;
        self.ai_panel.block_picker_open = false;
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
    }

    fn handle_ai_stream_msg(
        &mut self,
        request_id: u64,
        msg: AiStreamMsg,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = self.ai_panel.stream.as_mut() else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        match msg {
            AiStreamMsg::Delta(delta) => {
                active.partial.push_str(&delta);
                cx.notify();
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
                                },
                            );
                        }
                    }
                    Err(AiError::Cancelled) => {
                        if !finished.partial.trim().is_empty() {
                            self.ai_history.push_message(
                                finished.conversation_id,
                                Some(finished.provider_id),
                                AiHistoryMessage {
                                    role: AiMessageRole::Assistant,
                                    content: finished.partial,
                                    created_unix: now_unix(),
                                    cancelled: true,
                                },
                            );
                        }
                    }
                    Err(error) => {
                        // Never leaks raw API key: AiError redacts secrets internally.
                        if !finished.partial.trim().is_empty() {
                            self.ai_history.push_message(
                                finished.conversation_id,
                                Some(finished.provider_id),
                                AiHistoryMessage {
                                    role: AiMessageRole::Assistant,
                                    content: finished.partial,
                                    created_unix: now_unix(),
                                    cancelled: true,
                                },
                            );
                        }
                        self.ai_panel.error = Some(error.to_string());
                    }
                }
                cx.notify();
                false
            }
        }
    }

    /// Renders the standalone AI Assistant modal dialog (`Tool::Ai`).
    pub(super) fn ai_tool(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        close: fn(&mut Self, &mut Context<Self>),
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let (header, subtitle) = self.modal_header(
            Some(Icon::Layers),
            strings.panel_title.to_owned(),
            None,
            "ai.close",
            cx,
            close,
        );
        let dismiss = cx.listener(move |this, _event, _window, cx| close(this, cx));
        self.modal_with(
            window,
            "tool.ai",
            AI_MODAL_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .pb(metrics.scale(spacing::LOOSE))
                    .child(self.ai_panel_body(false, cx))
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
    pub(super) fn ai_side_panel(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(icons::icon(
                Icon::Layers,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_SECONDARY),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.panel_title),
            )
            .when(self.notes_enabled, |row| {
                row.child(
                    components::compact_button(
                        copy::notes_for(self.workspace.locale()).title,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("ai.side.switch_notes")
                    .debug_selector(|| "ai.side.switch_notes".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_notes_side_panel(cx);
                    })),
                )
            })
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id("ai.side.close")
                    .debug_selector(|| "ai.side.close".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.session_side_panel = None;
                        this.ai_panel.block_picker_open = false;
                        this.ai_panel.append_note_for = None;
                        cx.notify();
                    })),
            );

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
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .p(metrics.scale(spacing::SNUG))
                    .child(self.ai_panel_body(true, cx)),
            )
    }

    fn ai_panel_body(&self, in_side_panel: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let active_provider = self.active_ai_provider();
        let conv_id = self.ai_conversation_id();

        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .when(in_side_panel, |d| d.h_full().min_h_0());

        // Provider bar + Settings link + Clear history.
        let mut provider_bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0();

        if self.ai_providers.providers().is_empty() {
            provider_bar = provider_bar
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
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
                    .id("ai.open_settings")
                    .debug_selector(|| "ai.open_settings".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_ai_provider_settings(cx);
                    })),
                );
        } else {
            let selected_id = active_provider.map(AiProviderConfig::id);
            for (idx, provider) in self.ai_providers.providers().iter().enumerate() {
                let id = provider.id();
                let is_selected = selected_id == Some(id);
                provider_bar = provider_bar.child(
                    components::compact_button(
                        provider.name().to_owned(),
                        if is_selected {
                            Variant::Primary
                        } else {
                            Variant::Ghost
                        },
                        metrics,
                    )
                    .id(("ai.provider.pick", idx))
                    .debug_selector(move || format!("ai.provider.pick.{idx}"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_select_provider(id, cx);
                    })),
                );
            }
            provider_bar = provider_bar.child(
                components::compact_button(strings.open_provider_settings, Variant::Ghost, metrics)
                    .id("ai.open_settings")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_ai_provider_settings(cx);
                    })),
            );
        }
        root = root.child(provider_bar);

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
        if let Some(provider) = active_provider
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

        // Transcript area.
        let mut transcript = div()
            .id("ai.transcript")
            .debug_selector(|| "ai.transcript".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CANVAS))
            .when(in_side_panel, |d| d.flex_1().min_h_0().overflow_y_scroll())
            .when(!in_side_panel, |d| {
                d.max_h(metrics.scale(AI_MODAL_CHAT_MAX_HEIGHT))
                    .overflow_y_scroll()
            })
            .track_scroll(&self.ai_panel.scroll);

        let messages = self
            .ai_history
            .get(&conv_id)
            .map(|conv| conv.messages.as_slice())
            .unwrap_or(&[]);

        if messages.is_empty() && self.ai_panel.stream.is_none() {
            transcript = transcript.child(
                div()
                    .py(metrics.scale(spacing::SNUG))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .debug_selector(|| "ai.empty_chat".to_owned())
                    .child(strings.empty_chat),
            );
        } else {
            for (idx, msg) in messages.iter().enumerate() {
                transcript = transcript.child(self.render_ai_message(idx, msg, cx));
            }
        }

        // Active streaming bubble.
        if let Some(stream) = self.ai_panel.stream.as_ref() {
            transcript = transcript.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .p(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(palette::ACCENT))
                    .bg(theme::swatch(palette::RAISED))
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
                            .child(div().flex_1())
                            .child(
                                components::compact_button(strings.stop, Variant::Danger, metrics)
                                    .id("ai.stream.cancel")
                                    .debug_selector(|| "ai.stream.cancel".to_owned())
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.ai_cancel_stream(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.body_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(stream.partial.clone())),
                    ),
            );
        }
        root = root.child(transcript);

        // Error banner (secret-safe).
        if let Some(error) = self.ai_panel.error.as_ref() {
            root = root.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "ai.error".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(error.clone())),
                    ),
            );
        }

        // Explicit context attachment bar + privacy hint (R6).
        root = root.child(
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .whitespace_normal()
                .child(strings.context_privacy_hint),
        );

        let mut attach_row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                components::compact_button(strings.attach_selection, Variant::Ghost, metrics)
                    .id("ai.attach.selection")
                    .debug_selector(|| "ai.attach.selection".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_attach_active_selection(cx);
                    })),
            )
            .child(
                components::compact_button(strings.attach_block, Variant::Ghost, metrics)
                    .id("ai.attach.block")
                    .debug_selector(|| "ai.attach.block".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_panel.block_picker_open = !this.ai_panel.block_picker_open;
                        cx.notify();
                    })),
            )
            .child(
                components::compact_button(strings.attach_host, Variant::Ghost, metrics)
                    .id("ai.attach.host")
                    .debug_selector(|| "ai.attach.host".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_attach_active_host_metadata(cx);
                    })),
            );

        if !messages.is_empty() {
            attach_row = attach_row.child(div().flex_1()).child(
                components::compact_button(strings.clear_chat, Variant::Ghost, metrics)
                    .id("ai.clear_chat")
                    .debug_selector(|| "ai.clear_chat".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_clear_current_conversation(cx);
                    })),
            );
        }
        root = root.child(attach_row);

        // Inline command block picker (when expanded).
        if self.ai_panel.block_picker_open {
            root = root.child(self.render_ai_block_picker(cx));
        }

        // Visible, individually removable attached context chips (R6).
        if !self.ai_panel.context.is_empty() {
            let mut chips_row = div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "ai.context.chips".to_owned());

            for (idx, chip) in self.ai_panel.context.chips().iter().enumerate() {
                chips_row = chips_row.child(
                    div()
                        .flex()
                        .items_center()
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
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(chip.summary_label())),
                        )
                        .child(
                            div()
                                .id(("ai.chip.remove", idx))
                                .debug_selector(move || format!("ai.chip.remove.{idx}"))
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
            root = root.child(chips_row);
        }

        // Prompt composer + Send/Cancel button.
        let mut composer = div()
            .flex()
            .flex_none()
            .items_end()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0();

        if let Some(area) = self.ai_panel.prompt.as_ref() {
            composer = composer.child(div().flex_1().min_w_0().child(area.clone()));
        }
        if self.ai_panel.is_streaming() {
            composer = composer.child(
                components::button(strings.stop, Variant::Danger, metrics)
                    .id("ai.cancel")
                    .debug_selector(|| "ai.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_cancel_stream(cx);
                    })),
            );
        } else {
            composer = composer.child(
                components::button(strings.send, Variant::Primary, metrics)
                    .id("ai.send")
                    .debug_selector(|| "ai.send".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_send_prompt(cx);
                    })),
            );
        }
        root = root.child(composer);

        root
    }

    fn render_ai_block_picker(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let blocks = self
            .active_pane()
            .map(|pane| pane.read(cx).command_blocks())
            .unwrap_or_default();

        let mut panel = div()
            .flex()
            .flex_none()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::RAISED))
            .debug_selector(|| "ai.block_picker".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(strings.pick_block_heading),
            );

        if blocks.is_empty() {
            return panel.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .debug_selector(|| "ai.block_picker.empty".to_owned())
                    .child(strings.no_command_blocks),
            );
        }

        for (idx, block) in blocks.iter().rev().take(6).enumerate() {
            let cmd = block.command.clone();
            let output = block.output.clone();
            let exit_code = match block.status {
                shellune_terminal::BlockStatus::Exited(code) => Some(code),
                shellune_terminal::BlockStatus::Running
                | shellune_terminal::BlockStatus::Unknown => None,
            };
            let cwd = None;
            let label = if cmd.trim().is_empty() {
                format!("#{}", idx + 1)
            } else {
                cmd.lines().next().unwrap_or("").trim().to_owned()
            };
            panel = panel.child(
                components::compact_button(label, Variant::Ghost, metrics)
                    .id(("ai.block.pick", idx))
                    .debug_selector(move || format!("ai.block.pick.{idx}"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_attach_command_block(
                            CommandBlockContext {
                                command: cmd.clone(),
                                output: output.clone(),
                                exit_code,
                                cwd: cwd.clone(),
                            },
                            cx,
                        );
                    })),
            );
        }
        panel
    }

    fn render_ai_message(&self, idx: usize, msg: &AiHistoryMessage, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let is_assistant = msg.role == AiMessageRole::Assistant;
        let role_label = if is_assistant {
            strings.role_assistant
        } else {
            strings.role_user
        };
        let content = msg.content.clone();

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(if is_assistant {
                palette::RAISED
            } else {
                palette::SURFACE
            }))
            .debug_selector(move || format!("ai.msg.{idx}"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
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
                    }),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.body_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(content.clone())),
            );

        if is_assistant {
            // Render fenced command blocks with Insert & Confirm & Run buttons (R6).
            let code_blocks = extract_code_blocks(&content);
            for block in code_blocks {
                let b_idx = block.index;
                let code_insert = block.code.clone();
                let code_run = block.code.clone();
                let has_live = self
                    .shows_terminal(self.workspace.destination())
                    .then(|| self.active_pane())
                    .flatten()
                    .is_some_and(|pane| pane.read(cx).is_live());

                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .p(metrics.scale(spacing::TIGHT))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .bg(theme::swatch(palette::CANVAS))
                        .debug_selector(move || format!("ai.msg.{idx}.code.{b_idx}"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(components::tag(
                                    block.language.unwrap_or_else(|| "sh".to_owned()),
                                    metrics,
                                ))
                                .child(div().flex_1())
                                .child(
                                    components::compact_button_with_state(
                                        strings.insert_command,
                                        Variant::Secondary,
                                        if has_live {
                                            ControlState::Resting
                                        } else {
                                            ControlState::Disabled
                                        },
                                        metrics,
                                    )
                                    .id(("ai.code.insert", idx * 100 + b_idx))
                                    .debug_selector(move || format!("ai.msg.{idx}.insert.{b_idx}"))
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            this.stage_terminal_command(
                                                &code_insert,
                                                false,
                                                false,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    components::compact_button_with_state(
                                        strings.run_command,
                                        Variant::Primary,
                                        if has_live {
                                            ControlState::Resting
                                        } else {
                                            ControlState::Disabled
                                        },
                                        metrics,
                                    )
                                    .id(("ai.code.run", idx * 100 + b_idx))
                                    .debug_selector(move || format!("ai.msg.{idx}.run.{b_idx}"))
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            // R6: AI suggested commands ALWAYS require confirmation.
                                            this.stage_terminal_command(&code_run, true, true, cx);
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .max_h(metrics.scale(AI_CODE_MAX_HEIGHT))
                                .overflow_hidden()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(block.code)),
                        ),
                );
            }

            // R3: Save AI reply as new note or append to existing note (only when notes enabled).
            if self.notes_enabled {
                let save_body = content.clone();
                let first_line = content
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("AI Note")
                    .trim()
                    .trim_start_matches('#')
                    .trim()
                    .to_owned();
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .pt(metrics.scale(spacing::HALF))
                        .child(
                            components::compact_button(
                                strings.save_as_note,
                                Variant::Ghost,
                                metrics,
                            )
                            .id(("ai.msg.save_note", idx))
                            .debug_selector(move || format!("ai.msg.{idx}.save_note"))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    let _ = this.save_ai_reply_as_note(
                                        first_line.clone(),
                                        save_body.clone(),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::compact_button(
                                strings.append_to_note,
                                Variant::Ghost,
                                metrics,
                            )
                            .id(("ai.msg.append_note", idx))
                            .debug_selector(move || format!("ai.msg.{idx}.append_note"))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.ai_panel.append_note_for =
                                        if this.ai_panel.append_note_for == Some(idx) {
                                            None
                                        } else {
                                            Some(idx)
                                        };
                                    cx.notify();
                                },
                            )),
                        ),
                );

                if self.ai_panel.append_note_for == Some(idx) {
                    let mut picker = div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .p(metrics.scale(spacing::TIGHT))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .bg(theme::swatch(palette::CANVAS))
                        .debug_selector(move || format!("ai.msg.{idx}.append_picker"))
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(strings.pick_note_to_append),
                        );
                    if self.notes.notes().is_empty() {
                        picker = picker.child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(strings.no_notes_to_append),
                        );
                    } else {
                        let mut targets = div()
                            .id(("ai.append.scroll", idx))
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .max_h(metrics.scale(AI_APPEND_PICKER_MAX_HEIGHT))
                            .overflow_y_scroll();
                        for (n_idx, note) in self.notes.notes().iter().enumerate() {
                            let target_id = note.id();
                            let addition = content.clone();
                            targets = targets.child(
                                components::compact_button(
                                    note.title().to_owned(),
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id(("ai.append.target", idx * 1000 + n_idx))
                                .debug_selector(move || format!("ai.append.target.{n_idx}"))
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        let _ =
                                            this.append_ai_reply_to_note(target_id, &addition, cx);
                                    },
                                )),
                            );
                        }
                        picker = picker.child(targets);
                    }
                    card = card.child(picker);
                }
            }
        }

        card
    }

    // -----------------------------------------------------------------------
    // Settings -> Workspace -> AI Providers CRUD (R5, R9)
    // -----------------------------------------------------------------------

    /// Navigates directly to Settings -> Workspace -> AI Providers.
    pub fn open_ai_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.tool = None;
        self.settings_nav
            .select_item(super::settings::Item::AiProviders);
        self.workspace.select(Destination::Settings);
        cx.notify();
    }

    /// Opens the new AI provider form in Settings.
    pub fn open_new_ai_provider(&mut self, cx: &mut Context<Self>) {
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
        cx.observe(&base_url, |_, _, cx| cx.notify()).detach();
        self.ai_provider_delete = None;
        self.ai_provider_editor = Some(AiProviderEditor {
            id: None,
            name,
            protocol: AiProtocol::OpenAiCompatible,
            base_url,
            model,
            api_key,
            clear_api_key: false,
            allow_insecure_http: false,
            problem: None,
        });
        cx.notify();
    }

    /// Opens the edit form for an existing AI provider in Settings.
    pub fn open_edit_ai_provider(&mut self, id: AiProviderId, cx: &mut Context<Self>) {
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
        cx.observe(&base_url, |_, _, cx| cx.notify()).detach();
        self.ai_provider_delete = None;
        self.ai_provider_editor = Some(AiProviderEditor {
            id: Some(id),
            name,
            protocol: provider.protocol(),
            base_url,
            model,
            api_key,
            clear_api_key: false,
            allow_insecure_http: provider.allow_insecure_http(),
            problem: None,
        });
        cx.notify();
    }

    /// Validates and saves the active AI provider form, storing any API key in
    /// the encrypted `VaultStore` first before committing `ai_providers.json` (R5).
    pub fn save_ai_provider_editor(&mut self, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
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
                if let Some(editor) = self.ai_provider_editor.as_mut() {
                    editor.problem = Some(AiProviderSaveError::Problem(problem).text(locale));
                }
                cx.notify();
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
        match self.ai_providers.commit_book(to_commit) {
            Ok(()) => {
                self.note_data_changed(cx);
                if self
                    .ai_provider_editor
                    .as_ref()
                    .is_some_and(|editor| editor.id == form.editing)
                {
                    self.ai_provider_editor = None;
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
        }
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
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.ai_provider_editor.as_mut() {
                        editor.protocol = AiProtocol::OpenAiCompatible;
                        cx.notify();
                    }
                })),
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
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.ai_provider_editor.as_mut() {
                        editor.protocol = AiProtocol::Anthropic;
                        cx.notify();
                    }
                })),
            );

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
            .child(components::field_row(strings.field_name, metrics).child(editor.name.clone()))
            .child(components::field_row(strings.field_protocol, metrics).child(protocol_row))
            .child(
                components::field_row(strings.field_base_url, metrics)
                    .child(editor.base_url.clone()),
            )
            .child(components::field_row(strings.field_model, metrics).child(editor.model.clone()))
            .child(
                components::field_row(strings.field_api_key, metrics).child(editor.api_key.clone()),
            );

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
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(editor) = this.ai_provider_editor.as_mut() {
                            editor.clear_api_key = !editor.clear_api_key;
                            cx.notify();
                        }
                    }))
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
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if let Some(editor) = this.ai_provider_editor.as_mut() {
                                    editor.allow_insecure_http = !editor.allow_insecure_http;
                                    cx.notify();
                                }
                            }))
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
                    components::compact_button(strings.cancel, Variant::Ghost, metrics)
                        .id("settings.ai.editor.cancel")
                        .debug_selector(|| "settings.ai.editor.cancel".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.ai_provider_editor = None;
                            cx.notify();
                        })),
                )
                .child(
                    components::compact_button(strings.save_provider, Variant::Primary, metrics)
                        .id("settings.ai.editor.save")
                        .debug_selector(|| "settings.ai.editor.save".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.save_ai_provider_editor(cx);
                        })),
                ),
        )
    }

    /// Docked side-panel wrapper width, shared by Notes and AI side panels.
    pub(super) fn side_panel_width(&self) -> gpui::Pixels {
        self.metrics().scale(SIDE_PANEL_WIDTH)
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
    pub(crate) fn ai_provider_editor_problem_for_test(&self) -> Option<String> {
        self.ai_provider_editor
            .as_ref()
            .and_then(|editor| editor.problem.clone())
    }

    #[cfg(test)]
    pub(crate) fn ai_prompt_placeholder_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.ai_panel
            .prompt
            .as_ref()
            .map(|area| area.read(cx).placeholder().to_owned())
    }
}
