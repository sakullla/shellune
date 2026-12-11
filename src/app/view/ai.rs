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
    HostMetadataContext, MAX_CONTEXT_CHIP_CHARS, NoteContext, StreamEvent, StreamResponse,
    assemble_user_prompt,
};
use shellune_core::{
    AiProtocol, AiProviderConfig, AiProviderId, MdBlock, NoteId, SecretString,
    ai_requires_insecure_http_confirmation,
};
use shellune_storage::{AiHistoryMessage, AiMessageRole};
use shellune_terminal::{BlockStatus, CommandBlockId};

use super::ShelluneView;
use super::notes::AI_MODAL_WIDTH;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::ai::{
    AiConnectionTestState, AiLastRequest, AiModelsFetchState, AiProviderEditor, AiProviderOriginal,
    AiProviderPreset, AiProviderSaveError, AiStreamState, AiVaultKeyError, OPENAI_DEFAULT_BASE_URL,
    default_base_url_for_protocol, is_protocol_default_base_url,
};
use crate::app::components::{self, ButtonSize, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::markdown::{
    CodeAction, MarkdownOptions, parse_markdown_cached, render_markdown, selectable_plain_text,
};
use crate::app::nav::Destination;
use crate::app::notes::now_unix;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

/// Maximum height of the AI prompt input box before scrolling, before zoom.
const AI_PROMPT_MAX_HEIGHT: f32 = 120.0;

/// Maximum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MAX_HEIGHT: f32 = 360.0;
const AI_EMPTY_PROMPTS_MAX_WIDTH: f32 = 340.0;
const AI_EMPTY_COPY_MAX_WIDTH: f32 = 300.0;
const AI_EMPTY_EMBLEM_SIZE: f32 = 40.0;
const AI_EMPTY_EMBLEM_ICON_SIZE: f32 = 20.0;
const AI_COMPOSER_MIN_HEIGHT: f32 = 48.0;
const AI_THINKING_MAX_HEIGHT: f32 = 140.0;

/// Minimum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MIN_HEIGHT: f32 = 128.0;

/// What the AI dialog draws around its transcript, before zoom: the window margin,
/// the dialog's header, the thread bar, the toolbar, the composer with its hint and
/// the padding. The transcript gets what the window leaves, so the composer stays
/// inside a small window.
const AI_MODAL_CHAT_CHROME: f32 = 294.0;

/// Maximum height of the inline attached context chip preview card, before zoom.
const AI_CHIP_PREVIEW_MAX_HEIGHT: f32 = 76.0;

/// Maximum characters shown inside an inline attached context chip preview.
const AI_CHIP_PREVIEW_MAX_CHARS: usize = 600;

/// Maximum height of the `/` slash command popover, before zoom.
const AI_SLASH_MENU_MAX_HEIGHT: f32 = 180.0;

/// How many recent command blocks the attach menu offers.
const AI_ATTACH_BLOCKS: usize = 20;

/// How close to the end of the transcript still counts as "at the end", before zoom.
const AI_FOLLOW_SLACK: f32 = 24.0;

/// The widest a message bubble is drawn, as a share of the transcript.
const AI_BUBBLE_SHARE: f32 = 0.88;

/// The most of the composer's bottom row the model drop-down takes, so attach and
/// Send always keep their room beside a long provider and model name.
const AI_MODEL_SHARE: f32 = 0.7;

/// Minimum interval between intermediate streaming UI repaints (~30 fps).
/// First token and stream completion always paint immediately with zero delay.
const AI_STREAM_PAINT_INTERVAL: Duration = Duration::from_millis(33);

/// How `ai_dispatch` records the user turn in device-local history (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiDispatchMode {
    /// Append a brand-new user turn to the conversation.
    NewTurn,
    /// Reuse the failed or cancelled trailing user turn without duplicating it.
    Retry,
    /// Truncate from `truncate_from` (an assistant reply) and re-run the preceding user turn.
    Regenerate { truncate_from: usize },
    /// Truncate from `truncate_from` (a user turn) and send the edited prompt in its place.
    EditTurn { truncate_from: usize },
}

/// What selecting one `/` slash command does in the AI composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiSlashKind {
    /// Replaces composer text with a localized prompt template.
    Prompt(&'static str),
    /// Immediately attaches the active terminal's recent output lines.
    AttachRecentOutput,
    /// Starts a new conversation thread in the current scope.
    NewChat,
    /// Prompts to clear the current conversation.
    ClearChat,
}

/// One `/` slash command entry offered in the AI composer (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AiSlashCommand {
    name: &'static str,
    desc: &'static str,
    kind: AiSlashKind,
}

fn ai_slash_commands(locale: copy::Locale) -> [AiSlashCommand; 8] {
    let strings = copy::ai_for(locale);
    [
        AiSlashCommand {
            name: "explain",
            desc: strings.slash_explain_desc,
            kind: AiSlashKind::Prompt(strings.slash_explain_prompt),
        },
        AiSlashCommand {
            name: "command",
            desc: strings.slash_command_desc,
            kind: AiSlashKind::Prompt(strings.slash_command_prompt),
        },
        AiSlashCommand {
            name: "troubleshoot",
            desc: strings.slash_troubleshoot_desc,
            kind: AiSlashKind::Prompt(strings.slash_troubleshoot_prompt),
        },
        AiSlashCommand {
            name: "runbook",
            desc: strings.slash_runbook_desc,
            kind: AiSlashKind::Prompt(strings.slash_runbook_prompt),
        },
        AiSlashCommand {
            name: "summarize",
            desc: strings.slash_summarize_desc,
            kind: AiSlashKind::Prompt(strings.slash_summarize_prompt),
        },
        AiSlashCommand {
            name: "attach",
            desc: strings.slash_attach_desc,
            kind: AiSlashKind::AttachRecentOutput,
        },
        AiSlashCommand {
            name: "new",
            desc: strings.slash_new_desc,
            kind: AiSlashKind::NewChat,
        },
        AiSlashCommand {
            name: "clear",
            desc: strings.slash_clear_desc,
            kind: AiSlashKind::ClearChat,
        },
    ]
}

/// Action backing each row of the conversation menu beside the thread switcher.
#[derive(Clone, Copy, Debug)]
enum AiMoreAction {
    Rename,
    Delete,
    Clear,
    SendOnEnter,
    Settings,
}

/// Action backing each row of a reply's save menu (R3, R5).
#[derive(Clone, Copy, Debug)]
enum AiSaveAction {
    /// Open the note editor pre-filled with the reply, saved after review.
    Draft,
    /// Save the reply as a new note at once.
    Now,
    /// Append the reply to this note.
    Append(NoteId),
}

/// Action backing each row of a reply's keyboard menu.
#[derive(Clone, Copy, Debug)]
enum AiReplyAction {
    Copy,
    Save(AiSaveAction),
    /// Open the save menu on the append group.
    AppendMenu,
    Regenerate,
    Code(CodeAction, usize),
}

/// Action backing each row in the grouped `+ Attach` picker (R5).
enum AiAttachAction {
    Selection,
    RecentOutput,
    HostMetadata,
    CommandBlock(CommandBlockId),
    Note(NoteId),
    Disabled,
}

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
    ThinkingDelta(String),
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
            match msg {
                AiStreamMsg::ThinkingDelta(delta) => {
                    if let Some(AiStreamMsg::ThinkingDelta(tail)) = state.items.back_mut() {
                        tail.push_str(&delta);
                    } else {
                        state.items.push_back(AiStreamMsg::ThinkingDelta(delta));
                    }
                }
                AiStreamMsg::Delta(delta) => {
                    if let Some(AiStreamMsg::Delta(tail)) = state.items.back_mut() {
                        tail.push_str(&delta);
                    } else {
                        state.items.push_back(AiStreamMsg::Delta(delta));
                    }
                }
                other => state.items.push_back(other),
            }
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

    /// Drains all currently queued stream messages in one batch, waiting only when empty.
    async fn next_batch(&self) -> Option<Vec<AiStreamMsg>> {
        loop {
            let rx = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !state.items.is_empty() {
                    return Some(state.items.drain(..).collect());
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

/// Where `ai.streaming_elsewhere.jump` can take the user when a stream is running
/// in another thread or session (R4).
enum AiStreamJumpTarget {
    /// Another thread in the currently visible scope.
    SameScopeThread { scope: String, conv_id: String },
    /// An open session whose conversation owns the active stream.
    Session {
        session_id: shellune_core::SessionId,
        scope: String,
        conv_id: String,
    },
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
            if self.workspace.destination() == Destination::Ai {
                let fallback = if self.can_dock_to_side_panel() {
                    Destination::LocalShells
                } else {
                    Destination::Hosts
                };
                self.workspace.select(fallback);
            }
            if self.session_side_panel == Some(super::SessionSidePanel::Ai) {
                self.session_side_panel = None;
            }
            self.drop_ai_pickers();
            self.ai_reset_transient_ui();
        }
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Toggles whether Enter sends in the AI composer (Shift+Enter inserts a newline)
    /// and persists the preference strictly on this device (R4, R9).
    pub fn set_ai_send_on_enter(&mut self, send_on_enter: bool, cx: &mut Context<Self>) {
        if self.ai_send_on_enter == send_on_enter {
            return;
        }
        self.ai_send_on_enter = send_on_enter;
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Clears transient AI panel UI state (confirm bars, rename input, edit mode,
    /// chip preview, slash popover dismissal) without touching conversation history.
    pub(super) fn ai_reset_transient_ui(&mut self) {
        self.ai_panel.pending_clear = false;
        self.ai_panel.pending_delete_thread = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.editing_turn = None;
        self.ai_panel.preview_chip = None;
        self.ai_panel.slash_highlight = 0;
        self.ai_panel.slash_dismissed_text = None;
        self.ai_panel.keyboard_reply = None;
    }

    /// Handles one Escape step inside the AI panel (modal or side panel) in strict
    /// priority order: slash menu -> chip preview -> rename bar -> edit turn ->
    /// delete/clear confirm bars (R2, R4). Returns `true` if Escape was consumed.
    pub(super) fn ai_handle_escape_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let conv_id = self.ai_conversation_id();
        let has_messages = self
            .ai_history
            .get(&conv_id)
            .is_some_and(|conv| !conv.messages.is_empty());
        if !self.ai_slash_matches(cx).is_empty() {
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                self.ai_panel.slash_dismissed_text = Some(area.read(cx).text().to_owned());
            }
            self.ai_panel.slash_highlight = 0;
            cx.notify();
            return true;
        }
        if self
            .ai_panel
            .preview_chip
            .take()
            .is_some_and(|idx| idx < self.ai_panel.context.len())
        {
            cx.notify();
            return true;
        }
        if self
            .ai_panel
            .renaming_thread
            .as_ref()
            .is_some_and(|(target_id, _)| target_id == &conv_id)
        {
            self.ai_panel.renaming_thread = None;
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                window.focus(area.read(cx).focus_handle());
            }
            cx.notify();
            return true;
        }
        if self
            .ai_panel
            .editing_turn
            .as_ref()
            .is_some_and(|(target_conv, _)| target_conv == &conv_id)
        {
            self.ai_panel.editing_turn = None;
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                area.update(cx, |area, cx| area.replace_all("", cx));
                window.focus(area.read(cx).focus_handle());
            }
            cx.notify();
            return true;
        }
        if self.ai_panel.pending_delete_thread.as_deref() == Some(conv_id.as_str()) {
            self.ai_panel.pending_delete_thread = None;
            cx.notify();
            return true;
        }
        if self.ai_panel.pending_clear
            && has_messages
            && self.ai_panel.transcript_conversation.as_deref() == Some(conv_id.as_str())
        {
            self.ai_panel.pending_clear = false;
            cx.notify();
            return true;
        }
        false
    }

    /// Handles Escape on `Settings -> Workspace -> AI providers` for inline confirm
    /// bars and the provider editor form (R2, R4, R5).
    pub(super) fn ai_settings_handle_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.destination() != Destination::Settings
            || self.settings_nav.current() != super::settings::Item::AiProviders
        {
            return false;
        }
        if self.ai_provider_leave.is_some() {
            self.keep_ai_provider_editor(window, cx);
            return true;
        }
        if self.ai_provider_editor.is_some() {
            self.remember_ai_provider_editor_focus(window, cx);
            if self.request_ai_provider_editor_leave(AiProviderLeaveIntent::Cancel, cx) {
                self.close_ai_provider_editor(cx);
            }
            return true;
        }
        if self.ai_panel.pending_clear_all {
            self.ai_panel.pending_clear_all = false;
            cx.notify();
            return true;
        }
        if self.ai_provider_delete.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    /// Opens the Built-in AI Assistant: on the AI tab of the session side panel
    /// beside a terminal, or as a standalone dialog on pages without one (ADR-1).
    pub fn open_ai_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        if self.side_panel_context() {
            // The notes are kept behind the AI tab, an edited draft included.
            self.show_side_panel_tab(super::SessionSidePanel::Ai, cx);
            return;
        }
        // The AI dialog takes the place of the notes dialog: an edited note draft on
        // screen asks first, and the AI opens once the draft is discarded (ADR-5).
        if self.notes_editor_shown()
            && self.notes_ask_before(crate::app::notes::LeaveEditor::OpenAi, cx)
        {
            return;
        }
        self.ai_prepare_for_display(cx);
        self.open_fullscreen_destination(Destination::Ai, cx);
        cx.notify();
    }

    /// Readies the AI surface about to be shown: the composer exists, the transcript
    /// follows the active conversation, and the composer takes the keyboard.
    pub(super) fn ai_prepare_for_display(&mut self, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        self.ai_panel.sync_transcript(&conversation, slack);
        self.focus_ai_prompt_pending = true;
    }

    /// Whether the session's AI side panel is currently drawn on screen.
    pub(super) fn ai_side_panel_drawn(&self) -> bool {
        self.session_side_panel == Some(super::SessionSidePanel::Ai)
            && self.ai_enabled
            && self.tool.is_none()
            && self.side_panel_context()
            && !self.active.is_some_and(|id| self.files.is_open(id))
    }

    /// Opens the AI tab of the session side panel, or closes the panel when it
    /// already shows the AI (R1).
    pub fn toggle_ai_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        self.toggle_side_panel_tab(super::SessionSidePanel::Ai, cx);
    }

    /// Explicitly attaches one Runbook note as an AI context chip (deduplicated) and opens AI (R3, R5).
    pub fn attach_note_to_ai(&mut self, note_id: NoteId, cx: &mut Context<Self>) {
        if !self.ai_enabled || !self.notes_enabled {
            return;
        }
        let Some(note) = self.notes.get(note_id) else {
            return;
        };
        let locale = self.workspace.locale();
        let added = self
            .ai_panel
            .push_context_chip_dedup(ContextChip::Note(NoteContext::from_note(note)));
        if added {
            self.toast(
                Tone::Positive,
                copy::notes_for(locale).toast_attached_ai,
                None,
                cx,
            );
        } else {
            self.toast(
                Tone::Info,
                copy::ai_for(locale).chip_already_attached,
                None,
                cx,
            );
        }
        self.open_ai_panel(cx);
    }

    /// Explicitly attaches selected terminal text to AI context (deduplicated) and opens AI (R5, R6).
    pub fn attach_selection_text_to_ai(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.ai_enabled || text.trim().is_empty() {
            return;
        }
        let label = self.active.map(|id| self.tab_trusted_title(id));
        let added = self
            .ai_panel
            .push_context_chip_dedup(ContextChip::SelectedTerminalText { label, text });
        if !added {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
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

    /// Explicitly attaches the active terminal's recent output lines (last 100 lines,
    /// bounded to `MAX_CONTEXT_CHIP_CHARS`) when explicitly chosen by the user.
    pub fn ai_attach_recent_terminal_output(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let Some(pane) = self.active_pane() else {
            self.toast(
                Tone::Warning,
                copy::ai_for(self.workspace.locale()).attach_requires_terminal,
                None,
                cx,
            );
            return;
        };
        let bounded = pane.read(cx).tail_text(100, MAX_CONTEXT_CHIP_CHARS);
        let text = bounded.text.trim_end().to_owned();
        if text.trim().is_empty() {
            self.toast(
                Tone::Warning,
                copy::ai_for(self.workspace.locale()).no_selection_toast,
                None,
                cx,
            );
            return;
        }
        let lines = bounded.lines_returned.max(text.lines().count().max(1));
        let label = self.active.map(|id| self.tab_trusted_title(id));
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::RecentTerminalOutput { label, lines, text })
        {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Attaches one OSC 133/633 command block explicitly to the pending AI turn (deduplicated, R5, R6).
    pub fn ai_attach_command_block(&mut self, block: CommandBlockContext, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::CommandBlock(block))
        {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Attaches desensitized metadata for the active session's saved host (deduplicated, R5, R6).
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
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::HostMetadata(meta))
        {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Attaches one Runbook note directly inside the open AI panel without switching surfaces (R5).
    fn ai_attach_note_inline(&mut self, note_id: NoteId, cx: &mut Context<Self>) {
        if !self.ai_enabled || !self.notes_enabled {
            return;
        }
        let Some(note) = self.notes.get(note_id) else {
            return;
        };
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::Note(NoteContext::from_note(note)))
        {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Removes one visible context chip before sending (R6).
    pub fn ai_remove_context_chip(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.ai_panel.remove_context_chip(index) {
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

    /// The scope key (`"host:<uuid>"`, `"session:<uuid>"`, or `"global"`) for the
    /// active session or global workspace (R4).
    #[must_use]
    pub(super) fn ai_scope_key(&self) -> String {
        let (host_id, _) = self.active_session_host_and_group();
        if let Some(host_id) = host_id {
            return format!("host:{host_id}");
        }
        if let Some(session_id) = self.active {
            return format!("session:{session_id}");
        }
        "global".to_owned()
    }

    /// The active conversation thread id within the current scope (R4).
    #[must_use]
    pub(super) fn ai_conversation_id(&self) -> String {
        let scope = self.ai_scope_key();
        if let Some(active_id) = self.ai_panel.active_threads.get(&scope)
            && (self.ai_history.get(active_id).is_some()
                || self
                    .ai_panel
                    .stream
                    .as_ref()
                    .is_some_and(|stream| stream.conversation_id == *active_id)
                || active_id == &scope)
        {
            return active_id.clone();
        }
        if let Some(latest) = self.ai_history.threads_for_scope(&scope).first() {
            return latest.id.clone();
        }
        scope
    }

    /// Creates a brand-new conversation thread in the current scope and selects it (R4).
    pub fn ai_new_thread(&mut self, cx: &mut Context<Self>) -> String {
        let scope = self.ai_scope_key();
        let thread_id = self.ai_history.create_thread(scope.clone(), now_unix());
        self.ai_panel
            .active_threads
            .insert(scope, thread_id.clone());
        self.ai_reset_transient_ui();
        self.drop_ai_pickers();
        self.ai_panel.transcript_conversation = Some(thread_id.clone());
        self.ai_panel.jump_to_bottom();
        self.focus_ai_prompt_pending = true;
        cx.notify();
        thread_id
    }

    /// Switches the current scope to an existing conversation thread (R4).
    pub fn ai_select_thread(&mut self, thread_id: String, cx: &mut Context<Self>) {
        let scope = self.ai_scope_key();
        self.ai_panel
            .active_threads
            .insert(scope, thread_id.clone());
        self.ai_reset_transient_ui();
        self.drop_ai_pickers();
        self.ai_panel.transcript_conversation = Some(thread_id);
        self.ai_panel.jump_to_bottom();
        cx.notify();
    }

    /// Opens the inline rename field for the active conversation thread (R4).
    pub fn ai_start_rename_thread(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        let Some(conv) = self.ai_history.get(&conv_id) else {
            return;
        };
        let current_title = conv
            .title
            .clone()
            .or_else(|| conv.display_title())
            .unwrap_or_default();
        let placeholder = copy::ai_for(self.workspace.locale()).rename_thread_placeholder;
        let view = cx.entity().downgrade();
        let field = cx.new(|cx| {
            let mut field = TextField::with_text(placeholder, current_title, cx);
            field.on_submit(move |_, _window, app| {
                let _ = view.update(app, |this, cx| this.ai_commit_rename_thread(cx));
                true
            });
            field
        });
        self.ai_panel.pending_delete_thread = None;
        self.ai_panel.pending_clear = false;
        self.ai_inline_focus_pending = Some(field.read(cx).focus_handle().clone());
        self.ai_panel.renaming_thread = Some((conv_id, field));
        cx.notify();
    }

    /// Saves the inline thread rename and closes the rename bar (R4).
    pub fn ai_commit_rename_thread(&mut self, cx: &mut Context<Self>) {
        let Some((thread_id, field)) = self.ai_panel.renaming_thread.take() else {
            return;
        };
        let title = field.read(cx).text().to_owned();
        let _ = self.ai_history.rename_thread(&thread_id, title);
        self.focus_ai_prompt_pending = true;
        cx.notify();
    }

    /// Deletes one conversation thread by id, cancelling any stream running in it first (R4).
    pub fn ai_delete_thread(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        if self
            .ai_panel
            .stream
            .as_ref()
            .is_some_and(|stream| stream.conversation_id == thread_id)
        {
            let _ = self.ai_panel.cancel_active();
        }
        let deleted = self.ai_history.delete_thread(thread_id);
        self.ai_panel.prune_turn_metadata(thread_id, 0);
        self.ai_panel
            .active_threads
            .retain(|_, active| active.as_str() != thread_id);
        if self.ai_panel.error_conversation.as_deref() == Some(thread_id) {
            self.ai_panel.clear_start_error();
        }
        if self
            .ai_panel
            .last_request
            .as_ref()
            .is_some_and(|last| last.conversation_id == thread_id)
        {
            self.ai_panel.retryable = false;
            self.ai_panel.last_request = None;
        }
        self.ai_reset_transient_ui();
        self.drop_ai_pickers();
        let next_conv = self.ai_conversation_id();
        self.ai_panel.transcript_conversation = Some(next_conv);
        self.ai_panel.jump_to_bottom();
        if deleted {
            self.toast(
                Tone::Positive,
                copy::ai_for(self.workspace.locale()).toast_thread_deleted,
                None,
                cx,
            );
        }
        cx.notify();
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
            area.set_frameless(true, cx);
            area
        });
        // Send is available only while there is something to send; changing text
        // also re-arms the `/` slash command popover if it was dismissed earlier.
        // Only notify the root window when Send enablement or `/` slash visibility
        // actually changes, so normal typing never re-renders the whole workspace.
        cx.observe(&area, |this, area, cx| {
            let text = area.read(cx).text();
            let has_text = !text.trim().is_empty();
            let slash_active = text.starts_with('/');
            if this.ai_panel.slash_dismissed_text.as_deref() != Some(text) {
                this.ai_panel.slash_dismissed_text = None;
                this.ai_panel.slash_highlight = 0;
            }
            let send_toggled = has_text != this.ai_panel.prompt_has_text;
            let slash_changed = slash_active || this.ai_panel.prompt_slash_active;
            this.ai_panel.prompt_has_text = has_text;
            this.ai_panel.prompt_slash_active = slash_active;
            if send_toggled || slash_changed {
                cx.notify();
            }
        })
        .detach();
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

    /// Closes any drop-down the AI panel opened: the provider, the thread switcher,
    /// the attach menu, the more-actions menu and a reply's append-to-note list.
    pub(super) fn drop_ai_pickers(&mut self) {
        if matches!(
            self.open_picker_kind(),
            Some(
                PickerKind::AiProvider
                    | PickerKind::AiThread
                    | PickerKind::AiAttach
                    | PickerKind::AiMore
                    | PickerKind::AiSaveNote(_)
                    | PickerKind::AiReplyActions(_)
            )
        ) {
            self.open_picker = None;
        }
    }

    /// Matching `/` slash commands for the current composer text, or empty when the
    /// slash menu is inactive or dismissed (R4).
    fn ai_slash_matches(&self, cx: &App) -> Vec<AiSlashCommand> {
        let Some(area) = self.ai_panel.prompt.as_ref() else {
            return Vec::new();
        };
        let raw = area.read(cx).text();
        if self.ai_panel.slash_dismissed_text.as_deref() == Some(raw) {
            return Vec::new();
        }
        let trimmed = raw.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains('\n') || trimmed.contains(' ') {
            return Vec::new();
        }
        let query = trimmed[1..].to_lowercase();
        ai_slash_commands(self.workspace.locale())
            .into_iter()
            .filter(|cmd| {
                query.is_empty()
                    || cmd.name.contains(&query)
                    || cmd.desc.to_lowercase().contains(&query)
            })
            .collect()
    }

    /// Applies a chosen `/` slash command in the AI composer (R4).
    fn ai_apply_slash_command(
        &mut self,
        cmd: AiSlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_ai_prompt_field(cx);
        self.ai_panel.slash_highlight = 0;
        self.ai_panel.slash_dismissed_text = None;
        match cmd.kind {
            AiSlashKind::Prompt(prompt) => {
                if let Some(area) = self.ai_panel.prompt.clone() {
                    area.update(cx, |area, cx| area.replace_all(prompt, cx));
                    window.focus(area.read(cx).focus_handle());
                }
            }
            AiSlashKind::AttachRecentOutput => {
                if let Some(area) = self.ai_panel.prompt.clone() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                    window.focus(area.read(cx).focus_handle());
                }
                self.ai_attach_recent_terminal_output(cx);
            }
            AiSlashKind::NewChat => {
                if let Some(area) = self.ai_panel.prompt.clone() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                }
                self.ai_new_thread(cx);
            }
            AiSlashKind::ClearChat => {
                if let Some(area) = self.ai_panel.prompt.clone() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                }
                self.ai_panel.pending_clear = true;
            }
        }
        cx.notify();
    }

    /// Resolves where `ai.streaming_elsewhere.jump` can navigate for the active
    /// stream, or `None` when the streaming conversation cannot be focused from
    /// here (for example, a global stream after opening a session, or a local
    /// session that has since closed) (R4).
    fn ai_streaming_jump_target(&self) -> Option<AiStreamJumpTarget> {
        let stream = self.ai_panel.stream.as_ref()?;
        let conv_id = stream.conversation_id.clone();
        let scope = stream.scope.clone();
        if scope == self.ai_scope_key() {
            return Some(AiStreamJumpTarget::SameScopeThread { scope, conv_id });
        }
        let session_id = stream
            .session_id
            .filter(|sid| self.workspace.session(*sid).is_some() && !self.is_closed(*sid))
            .or_else(|| {
                let host_str = scope.strip_prefix("host:")?;
                self.workspace
                    .sessions()
                    .items()
                    .iter()
                    .find(|session| {
                        !matches!(session.state(), shellune_core::SessionState::Closed)
                            && match session.kind() {
                                shellune_core::SessionKind::Remote { host }
                                | shellune_core::SessionKind::Rdp { host }
                                | shellune_core::SessionKind::Vnc { host }
                                | shellune_core::SessionKind::Serial { host }
                                | shellune_core::SessionKind::Telnet { host } => {
                                    host.to_string() == host_str
                                }
                                shellune_core::SessionKind::Local { .. } => false,
                            }
                    })
                    .map(shellune_core::Session::id)
            })?;
        Some(AiStreamJumpTarget::Session {
            session_id,
            scope,
            conv_id,
        })
    }

    /// Jumps to the session and conversation thread where a stream is currently running (R4).
    pub fn ai_jump_to_streaming_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.ai_streaming_jump_target() else {
            return;
        };
        match target {
            AiStreamJumpTarget::SameScopeThread { scope, conv_id } => {
                self.ai_panel.active_threads.insert(scope, conv_id.clone());
                self.ai_panel.transcript_conversation = Some(conv_id);
                self.ai_panel.jump_to_bottom();
            }
            AiStreamJumpTarget::Session {
                session_id,
                scope,
                conv_id,
            } => {
                self.ai_panel.active_threads.insert(scope, conv_id);
                self.activate_in(session_id, window, cx);
                self.open_ai_panel(cx);
            }
        }
        cx.notify();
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
                self.ai_history.push_message_in_scope(
                    active.conversation_id,
                    Some(active.scope),
                    Some(active.provider_id),
                    AiHistoryMessage::assistant(active.partial, now_unix(), true),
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

    /// Clears the current conversation's device-local history, cancelling any active
    /// stream running in that conversation first so it cannot resurrect history (R5).
    pub fn ai_clear_current_conversation(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        if self
            .ai_panel
            .stream
            .as_ref()
            .is_some_and(|stream| stream.conversation_id == conv_id)
        {
            let _ = self.ai_panel.cancel_active();
        }
        self.ai_history.clear_conversation(&conv_id);
        self.ai_panel.prune_turn_metadata(&conv_id, 0);
        self.ai_panel
            .active_threads
            .retain(|_, active| active.as_str() != conv_id.as_str());
        self.drop_ai_pickers();
        self.ai_reset_transient_ui();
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
        let next_conv = self.ai_conversation_id();
        self.ai_panel.transcript_conversation = Some(next_conv);
        self.ai_panel.jump_to_bottom();
        self.toast(
            Tone::Positive,
            copy::ai_for(self.workspace.locale()).toast_history_cleared,
            None,
            cx,
        );
        cx.notify();
    }

    /// Clears all device-local AI conversation history, cancelling any active stream
    /// first so it cannot write an orphaned reply back to disk (R4, R5).
    pub fn ai_clear_all_history(&mut self, cx: &mut Context<Self>) {
        let _ = self.ai_panel.cancel_active();
        self.ai_history.clear_all();
        self.ai_panel.turn_contexts.clear();
        self.ai_panel.turn_thinking.clear();
        self.ai_panel.thinking_expanded.clear();
        self.ai_panel.active_threads.clear();
        self.ai_panel.clear_start_error();
        self.drop_ai_pickers();
        self.ai_reset_transient_ui();
        self.ai_panel.pending_clear_all = false;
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

    /// Loads an existing user message into the composer for Edit & Resend (R4).
    pub fn ai_start_edit_turn(
        &mut self,
        msg_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        let conv_id = self.ai_conversation_id();
        let Some(text) = self
            .ai_history
            .get(&conv_id)
            .and_then(|conv| conv.messages.get(msg_idx))
            .filter(|msg| msg.role == AiMessageRole::User)
            .map(|msg| msg.content.clone())
        else {
            return;
        };
        self.ensure_ai_prompt_field(cx);
        if let Some(prior_ctx) = self
            .ai_panel
            .turn_contexts
            .get(&(conv_id.clone(), msg_idx))
            .cloned()
        {
            self.ai_panel.context = prior_ctx;
            if !self.notes_enabled {
                self.ai_panel.strip_note_chips();
            }
        }
        self.ai_panel.editing_turn = Some((conv_id, msg_idx));
        self.ai_panel.pending_clear = false;
        self.ai_panel.pending_delete_thread = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.slash_dismissed_text = None;
        if let Some(area) = self.ai_panel.prompt.clone() {
            area.update(cx, |area, cx| area.replace_all(&text, cx));
            window.focus(area.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Cancels an active Edit & Resend turn and clears the composer (R4).
    pub fn ai_cancel_edit_turn(&mut self, cx: &mut Context<Self>) {
        if self.ai_panel.editing_turn.take().is_some() {
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                area.update(cx, |area, cx| area.replace_all("", cx));
            }
            cx.notify();
        }
    }

    /// Regenerates a completed assistant reply by truncating from `msg_idx` onward
    /// and re-sending the preceding user turn without duplicating it in history (R4).
    pub fn ai_regenerate_message(&mut self, msg_idx: usize, cx: &mut Context<Self>) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let Some((user_idx, user_prompt)) = self.ai_history.get(&conv_id).and_then(|conv| {
            let msg = conv.messages.get(msg_idx)?;
            if msg.role != AiMessageRole::Assistant || msg.cancelled {
                return None;
            }
            conv.messages[..msg_idx]
                .iter()
                .enumerate()
                .rev()
                .find(|(_, m)| m.role == AiMessageRole::User)
                .map(|(i, m)| (i, m.content.clone()))
        }) else {
            return;
        };
        let chips = self
            .ai_panel
            .turn_contexts
            .get(&(conv_id.clone(), user_idx))
            .cloned()
            .or_else(|| {
                self.ai_panel
                    .last_request
                    .as_ref()
                    .filter(|last| last.conversation_id == conv_id && last.prompt == user_prompt)
                    .map(|last| last.chips.clone())
            })
            .unwrap_or_default();
        let _ = self.ai_dispatch(
            conv_id,
            scope,
            user_prompt,
            chips,
            AiDispatchMode::Regenerate {
                truncate_from: msg_idx,
            },
            cx,
        );
        cx.notify();
    }

    /// Sends the current prompt + explicitly attached context chips to the active
    /// AI provider on a background thread and streams SSE deltas into the panel (R4, R5, R6).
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
        let scope = self.ai_scope_key();
        let editing_idx = self
            .ai_panel
            .editing_turn
            .as_ref()
            .filter(|(target_conv, _)| *target_conv == conv_id)
            .map(|(_, idx)| *idx);
        let mode = match editing_idx {
            Some(truncate_from) => AiDispatchMode::EditTurn { truncate_from },
            None => AiDispatchMode::NewTurn,
        };
        match self.ai_dispatch(conv_id, scope, prompt_text, context, mode, cx) {
            Ok(()) => {
                self.ai_panel.editing_turn = None;
                self.ai_panel.preview_chip = None;
                self.ai_panel.slash_dismissed_text = None;
                self.ai_panel.slash_highlight = 0;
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
    /// stopped, reusing the failed user turn in place without duplicating it (R4).
    /// What is in the composer now is left alone (ADR-4). Only the conversation that
    /// asked it can send it again, and it goes back there (R2).
    pub fn ai_retry_last(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let conversation = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let Some(last) = self.ai_panel.retry_for(&conversation).cloned() else {
            return;
        };
        let _ = self.ai_dispatch(
            last.conversation_id,
            scope,
            last.prompt,
            last.chips,
            AiDispatchMode::Retry,
            cx,
        );
        cx.notify();
    }

    /// Starts one turn of `conv_id` with `prompt_text` and `context`. When the turn
    /// cannot start - no provider, a locked Vault - the reason is shown and `context`
    /// is handed back without modifying local history.
    fn ai_dispatch(
        &mut self,
        conv_id: String,
        scope: String,
        prompt_text: String,
        context: ExplicitContext,
        mode: AiDispatchMode,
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

        let context_labels: Vec<String> = context
            .chips()
            .iter()
            .map(ContextChip::summary_label)
            .collect();

        let display_user_text = if prompt_text.is_empty() {
            context_labels.join(", ")
        } else {
            prompt_text.clone()
        };

        let history: Vec<ChatMessage> = match mode {
            AiDispatchMode::NewTurn => {
                let history = build_chat_history(
                    self.ai_history.get(&conv_id),
                    None,
                    &self.ai_panel.turn_contexts,
                );
                self.ai_history.push_message_in_scope(
                    conv_id.clone(),
                    Some(scope.clone()),
                    Some(provider.id()),
                    AiHistoryMessage::user(display_user_text, now_unix())
                        .with_context_labels(context_labels),
                );
                history
            }
            AiDispatchMode::EditTurn { truncate_from } => {
                self.ai_history.truncate_from(&conv_id, truncate_from);
                self.ai_panel.prune_turn_metadata(&conv_id, truncate_from);
                let history = build_chat_history(
                    self.ai_history.get(&conv_id),
                    None,
                    &self.ai_panel.turn_contexts,
                );
                self.ai_history.push_message_in_scope(
                    conv_id.clone(),
                    Some(scope.clone()),
                    Some(provider.id()),
                    AiHistoryMessage::user(display_user_text, now_unix())
                        .with_context_labels(context_labels),
                );
                history
            }
            AiDispatchMode::Regenerate { truncate_from } => {
                self.ai_history.truncate_from(&conv_id, truncate_from);
                self.ai_panel.prune_turn_metadata(&conv_id, truncate_from);
                let trailing_user_idx = self.ai_history.get(&conv_id).and_then(|conv| {
                    conv.messages
                        .last()
                        .filter(|msg| msg.role == AiMessageRole::User)
                        .map(|_| conv.messages.len() - 1)
                });
                let history = build_chat_history(
                    self.ai_history.get(&conv_id),
                    trailing_user_idx,
                    &self.ai_panel.turn_contexts,
                );
                self.ai_history.ensure_last_user_turn(
                    conv_id.clone(),
                    Some(scope.clone()),
                    Some(provider.id()),
                    AiHistoryMessage::user(display_user_text, now_unix())
                        .with_context_labels(context_labels),
                );
                history
            }
            AiDispatchMode::Retry => {
                let _ = self.ai_history.pop_trailing_cancelled_assistant(&conv_id);
                let trailing_matching_user = self.ai_history.get(&conv_id).and_then(|conv| {
                    conv.messages
                        .last()
                        .filter(|msg| {
                            msg.role == AiMessageRole::User && msg.content == display_user_text
                        })
                        .map(|_| conv.messages.len() - 1)
                });
                let history = build_chat_history(
                    self.ai_history.get(&conv_id),
                    trailing_matching_user,
                    &self.ai_panel.turn_contexts,
                );
                self.ai_history.ensure_last_user_turn(
                    conv_id.clone(),
                    Some(scope.clone()),
                    Some(provider.id()),
                    AiHistoryMessage::user(display_user_text, now_unix())
                        .with_context_labels(context_labels),
                );
                history
            }
        };

        // Remember attached context chips for this user turn so follow-up turns,
        // Regenerate, and Edit & Resend retain the attached context in memory.
        if !context.is_empty()
            && let Some(user_idx) = self
                .ai_history
                .get(&conv_id)
                .and_then(|conv| conv.messages.len().checked_sub(1))
        {
            self.ai_panel
                .turn_contexts
                .insert((conv_id.clone(), user_idx), context.clone());
        }

        // Kept so a failed or stopped turn can be sent again as it was.
        self.ai_panel.last_request = Some(AiLastRequest {
            conversation_id: conv_id.clone(),
            prompt: prompt_text.clone(),
            chips: context.clone(),
            failure: None,
        });
        self.ai_panel.retryable = false;
        self.ai_panel.pending_clear = false;
        self.ai_panel.pending_delete_thread = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.preview_chip = None;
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
        let session_id = self.active;
        self.ai_panel.clear_start_error();
        self.ai_panel.stream = Some(AiStreamState::new(
            request_id,
            Arc::clone(&cancel),
            conv_id,
            scope,
            session_id,
            provider.id(),
        ));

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
                |event| match event {
                    StreamEvent::ThinkingDelta(delta) => {
                        worker_queue.push(AiStreamMsg::ThinkingDelta(delta));
                    }
                    StreamEvent::TextDelta(delta) => {
                        worker_queue.push(AiStreamMsg::Delta(delta));
                    }
                    StreamEvent::ToolCallDelta { .. } | StreamEvent::Done { .. } => {}
                },
            );
            worker_queue.push(AiStreamMsg::Finished(result));
            worker_queue.close();
        });

        cx.spawn(async move |view, cx| {
            while let Some(batch) = queue.next_batch().await {
                let keep_going = view
                    .update(cx, |this, cx| {
                        this.handle_ai_stream_batch(request_id, batch, cx)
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

    fn handle_ai_stream_batch(
        &mut self,
        request_id: u64,
        batch: Vec<AiStreamMsg>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut saw_delta = false;
        let mut finished_result: Option<Result<StreamResponse, AiError>> = None;
        for msg in batch {
            match msg {
                AiStreamMsg::ThinkingDelta(delta) => {
                    let Some(active) = self.ai_panel.stream.as_mut() else {
                        return false;
                    };
                    if active.request_id != request_id {
                        return false;
                    }
                    active.thinking.push_str(&delta);
                    saw_delta = true;
                }
                AiStreamMsg::Delta(delta) => {
                    let Some(active) = self.ai_panel.stream.as_mut() else {
                        return false;
                    };
                    if active.request_id != request_id {
                        return false;
                    }
                    active.partial.push_str(&delta);
                    saw_delta = true;
                }
                AiStreamMsg::Finished(result) => {
                    finished_result = Some(result);
                }
            }
        }

        if let Some(result) = finished_result {
            return self.handle_ai_stream_msg(request_id, AiStreamMsg::Finished(result), cx);
        }

        if !saw_delta {
            return true;
        }

        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        let Some(active) = self.ai_panel.stream.as_mut() else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        let visible = active.conversation_id == conversation;
        if !visible {
            return true;
        }

        let now = std::time::Instant::now();
        let paint_now = active
            .last_paint
            .is_none_or(|prev| now.saturating_duration_since(prev) >= AI_STREAM_PAINT_INTERVAL);
        if paint_now {
            active.last_paint = Some(now);
            active.paint_scheduled = false;
            self.ai_panel.sync_transcript(&conversation, slack);
            let _ = self.ai_panel.new_content();
            cx.notify();
        } else if !active.paint_scheduled {
            let remaining = active
                .last_paint
                .map(|prev| {
                    AI_STREAM_PAINT_INTERVAL.saturating_sub(now.saturating_duration_since(prev))
                })
                .unwrap_or(AI_STREAM_PAINT_INTERVAL);
            active.paint_scheduled = true;
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(remaining).await;
                let _ = view.update(cx, |this, cx| {
                    let Some(active) = this.ai_panel.stream.as_mut() else {
                        return;
                    };
                    if active.request_id != request_id {
                        return;
                    }
                    active.paint_scheduled = false;
                    active.last_paint = Some(std::time::Instant::now());
                    let active_conv = active.conversation_id.clone();
                    let conversation = this.ai_conversation_id();
                    if active_conv == conversation {
                        let slack = this.metrics().scale(AI_FOLLOW_SLACK);
                        this.ai_panel.sync_transcript(&conversation, slack);
                        let _ = this.ai_panel.new_content();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        true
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
            AiStreamMsg::ThinkingDelta(delta) => {
                active.thinking.push_str(&delta);
                if visible {
                    self.ai_panel.sync_transcript(&conversation, slack);
                    let _ = self.ai_panel.new_content();
                    cx.notify();
                }
                true
            }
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
                        let thinking = if response.thinking.is_empty() {
                            finished.thinking
                        } else {
                            response.thinking
                        };
                        if !content.trim().is_empty() {
                            let conv_id_for_meta = finished.conversation_id.clone();
                            self.ai_history.push_message_in_scope(
                                finished.conversation_id,
                                Some(finished.scope),
                                Some(finished.provider_id),
                                AiHistoryMessage::assistant(content, now_unix(), false),
                            );
                            if !thinking.trim().is_empty()
                                && let Some(msg_idx) = self
                                    .ai_history
                                    .get(&conv_id_for_meta)
                                    .and_then(|conv| conv.messages.len().checked_sub(1))
                            {
                                self.ai_panel
                                    .turn_thinking
                                    .insert((conv_id_for_meta, msg_idx), thinking);
                            }
                        }
                    }
                    Err(AiError::Cancelled) => {
                        self.ai_panel
                            .mark_unfinished(&finished.conversation_id, None);
                        if !finished.partial.trim().is_empty() {
                            self.ai_history.push_message_in_scope(
                                finished.conversation_id,
                                Some(finished.scope),
                                Some(finished.provider_id),
                                AiHistoryMessage::assistant(finished.partial, now_unix(), true),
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
                            self.ai_history.push_message_in_scope(
                                finished.conversation_id,
                                Some(finished.scope),
                                Some(finished.provider_id),
                                AiHistoryMessage::assistant(finished.partial, now_unix(), true),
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
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::Sparkle),
            strings.panel_title.to_owned(),
            None,
            None,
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

    /// Renders the full-screen Built-in AI workspace (`Destination::Ai`) (R1).
    ///
    /// Delegates cleanly to the shared AI panel body while offering a header
    /// Dock-to-Side-Panel button whenever an active terminal session exists.
    pub(super) fn ai_fullscreen_page(&mut self, _window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::shared_for(locale);
        let can_dock = self.can_dock_to_side_panel();

        let dock_button = components::icon_only_button_with_state(
            Icon::Sidebar,
            if can_dock {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            },
            metrics,
        )
        .flex_none()
        .id("ai.fullscreen.dock")
        .debug_selector(|| "ai.fullscreen.dock".to_owned())
        .tooltip(components::tooltip(if can_dock {
            shared.dock_side_panel
        } else {
            shared.dock_no_terminal
        }))
        .when(can_dock, |btn| {
            btn.on_click(cx.listener(|this, _event, window, cx| {
                this.dock_fullscreen_to_side_panel(super::SessionSidePanel::Ai, window, cx);
            }))
        });

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::SNUG))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "ai.fullscreen.header".to_owned())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(icons::icon(
                        Icon::Sparkle,
                        metrics.icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.title_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.panel_title),
                    ),
            )
            .child(dock_button);

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "ai.fullscreen".to_owned())
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::SNUG))
                    .child(self.ai_panel_body(true, px(0.0), cx)),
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

        root = root.child(self.ai_thread_bar(&conv_id, cx));
        if let Some((ref target_id, ref rename_field)) = self.ai_panel.renaming_thread
            && target_id == &conv_id
        {
            root = root.child(self.ai_thread_rename_bar(rename_field.clone(), cx));
        }
        if self.ai_panel.pending_delete_thread.as_deref() == Some(conv_id.as_str()) {
            root = root.child(self.ai_thread_delete_confirm_bar(&conv_id, cx));
        }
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
        // A reply streaming into another conversation is not drawn here (R2).
        let partial = self.ai_panel.partial_for(&conv_id);
        let is_empty_chat = messages.is_empty() && partial.is_none();
        // The dialog is centred, so a transcript that grew line by line moved the
        // thread bar, its open menu and the composer under the pointer while a reply
        // streamed. A conversation takes the transcript's full height at once and the
        // text scrolls inside it; only the empty chat keeps the compact height.
        let modal_chat_min = if is_empty_chat {
            metrics.scale(AI_MODAL_CHAT_MIN_HEIGHT).min(modal_chat_max)
        } else {
            modal_chat_max
        };

        let mut lines = div()
            .id("ai.transcript.lines")
            .debug_selector(|| "ai.transcript.lines".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .pr(metrics.scale(spacing::TIGHT))
            .when(in_side_panel, |d| d.flex_1().min_h_0().overflow_y_scroll())
            .when(!in_side_panel, |d| {
                d.min_h(modal_chat_min)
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
                        this.ai_panel.keyboard_reply = None;
                        window.focus(area.read(cx).focus_handle());
                        cx.stop_propagation();
                    }
                    return;
                }
                // ↑/↓ walk the replies and Enter opens every action of the one the
                // keyboard is on, so nothing under a reply needs the pointer.
                if modifiers.number_of_modifiers() == 0
                    && this.ai_transcript_reply_key(event.keystroke.key.as_str(), window, cx)
                {
                    cx.stop_propagation();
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

        if is_empty_chat {
            lines = lines.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .when(in_side_panel, |wrap| wrap.flex_1())
                    .child(self.ai_empty_state(cx)),
            );
        } else {
            let last_reply = messages
                .iter()
                .rposition(|msg| msg.role == AiMessageRole::Assistant);
            let keyboard = self.ai_keyboard_reply();
            for (idx, msg) in messages.iter().enumerate() {
                let pinned = self.ai_reply_actions_pinned(idx, last_reply, keyboard);
                lines = lines.child(self.render_ai_message(
                    idx,
                    msg,
                    pinned,
                    keyboard == Some(idx),
                    cx,
                ));
            }
        }
        if let Some(stream) = self
            .ai_panel
            .stream
            .as_ref()
            .filter(|stream| stream.conversation_id == conv_id)
        {
            lines = lines.child(self.ai_streaming_bubble(stream, cx));
        }
        // The way back to the newest text has a strip of its own under the scrolled
        // text, so it never lies over a reply or a code block's buttons (ADR-2).
        let jump_strip = metrics.compact_control_height();
        root = root.child(
            div()
                .debug_selector(|| "ai.transcript".to_owned())
                .relative()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .when(in_side_panel, |d| d.flex_1().min_h_0())
                .when(way_down.is_some(), |d| d.pb(jump_strip))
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

        // Bottom dock: integrated composer card, full-width provider/actions row,
        // and compact keyboard hint under one hairline rule.
        let mut input = div()
            .debug_selector(|| "ai.input".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .pt(metrics.scale(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER));

        // A reply streaming into another conversation keeps its Stop and its outcome
        // there; offer direct Jump and Stop controls so the user is never stuck (R4).
        if self.ai_panel.streaming_elsewhere(&conv_id) {
            let can_jump = self.ai_streaming_jump_target().is_some();
            input = input.child(
                components::banner(Tone::Info, metrics)
                    .flex_none()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "ai.streaming_elsewhere".to_owned())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HALF))
                            .child(components::loading_indicator(metrics))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(metrics.caption_size())
                                    .whitespace_normal()
                                    .child(strings.streaming_elsewhere),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HALF))
                            .when(can_jump, |row| {
                                row.child(
                                    components::compact_button(
                                        strings.jump_to_active_chat,
                                        Variant::Secondary,
                                        metrics,
                                    )
                                    .flex_none()
                                    .id("ai.streaming_elsewhere.jump")
                                    .debug_selector(|| "ai.streaming_elsewhere.jump".to_owned())
                                    .on_click(cx.listener(
                                        |this, _event, window, cx| {
                                            cx.stop_propagation();
                                            this.ai_jump_to_streaming_chat(window, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                components::compact_button(
                                    strings.stop_stream,
                                    Variant::Danger,
                                    metrics,
                                )
                                .flex_none()
                                .id("ai.streaming_elsewhere.stop")
                                .debug_selector(|| "ai.streaming_elsewhere.stop".to_owned())
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.ai_cancel_stream(cx);
                                    },
                                )),
                            ),
                    ),
            );
        }

        // Inline banner while editing an earlier user turn (Edit & Resend, R4).
        if self
            .ai_panel
            .editing_turn
            .as_ref()
            .is_some_and(|(target_conv, _)| target_conv == &conv_id)
        {
            input = input.child(
                components::banner(Tone::Info, metrics)
                    .flex_row()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "ai.editing_banner".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.editing_turn_notice),
                    )
                    .child(
                        components::compact_button(strings.cancel, Variant::Ghost, metrics)
                            .flex_none()
                            .id("ai.editing.cancel")
                            .debug_selector(|| "ai.editing.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.ai_cancel_edit_turn(cx);
                            })),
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
        let strip = metrics.compact_control_height();
        // Centred in the strip the transcript keeps free under its text, just above
        // the composer (ADR-2).
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(strip)
            .flex()
            .items_center()
            .justify_center()
            .child(
                components::floating_bar(metrics)
                    .flex_shrink()
                    .min_w_0()
                    .max_w_full()
                    .h(strip - metrics.scale(spacing::HAIRLINE))
                    .items_center()
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded_full()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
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

    /// Compact per-scope conversation thread switcher row: current thread selector,
    /// New chat, Rename, and Delete (R4).
    fn ai_thread_bar(&self, conv_id: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let scope = self.ai_scope_key();
        let threads = self.ai_history.threads_for_scope(&scope);
        let stored_active = self.ai_history.get(conv_id);
        let active_title = stored_active
            .and_then(shellune_storage::AiConversation::display_title)
            .unwrap_or_else(|| strings.new_chat.to_owned());
        let thread_count_badge =
            (threads.len() > 1).then(|| SharedString::from(threads.len().to_string()));
        let now = now_unix();

        let mut thread_ids: Vec<String> = Vec::with_capacity(threads.len().max(1));
        let mut items: Vec<PickerItem> = Vec::with_capacity(threads.len().max(1));
        for (idx, conv) in threads.iter().enumerate() {
            let label = conv
                .display_title()
                .unwrap_or_else(|| strings.new_chat.to_owned());
            let count_str = conv.messages.len().to_string();
            let detail = if conv.updated_unix > 0 {
                format!(
                    "{} · {}",
                    copy::fill(strings.thread_message_count, &[("count", &count_str)]),
                    copy::relative_time(conv.updated_unix, now, locale)
                )
            } else {
                copy::fill(strings.thread_message_count, &[("count", &count_str)])
            };
            items.push(
                PickerItem::new(format!("ai.thread.pick.{idx}"), label)
                    .detail(detail)
                    .chosen(conv.id == conv_id),
            );
            thread_ids.push(conv.id.clone());
        }
        if items.is_empty() {
            items.push(PickerItem::new("ai.thread.pick.0", strings.new_chat).chosen(true));
            thread_ids.push(conv_id.to_owned());
        }

        let has_stored_thread = stored_active.is_some();
        let has_messages = stored_active.is_some_and(|conv| !conv.messages.is_empty());
        // The conversation's own actions live together in one menu beside the
        // switcher: renaming, deleting and clearing it, then how the assistant works.
        let more = [
            (
                PickerItem::new("ai.thread.rename", strings.rename_thread)
                    .icon(Icon::Pencil)
                    .group(strings.conversation_group)
                    .enabled(has_stored_thread),
                AiMoreAction::Rename,
            ),
            (
                PickerItem::new("ai.thread.delete", strings.delete_thread)
                    .icon(Icon::Trash)
                    .group(strings.conversation_group)
                    .enabled(has_stored_thread),
                AiMoreAction::Delete,
            ),
            (
                PickerItem::new("ai.clear_chat", strings.clear_chat)
                    .icon(Icon::Close)
                    .group(strings.conversation_group)
                    .enabled(has_messages),
                AiMoreAction::Clear,
            ),
            (
                PickerItem::new("ai.more.send_on_enter", strings.send_on_enter_toggle)
                    .group(strings.assistant_group)
                    .chosen(self.ai_send_on_enter),
                AiMoreAction::SendOnEnter,
            ),
            (
                PickerItem::new("ai.more.settings", strings.provider_settings)
                    .icon(Icon::Settings)
                    .group(strings.assistant_group),
                AiMoreAction::Settings,
            ),
        ];
        let (more_items, more_actions): (Vec<PickerItem>, Vec<AiMoreAction>) =
            more.into_iter().unzip();
        let more_count = more_items.len();
        let delete_target = conv_id.to_owned();

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .pb(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .debug_selector(|| "ai.thread_bar".to_owned())
            .child(
                div()
                    .id("ai.thread.select_wrap")
                    .flex_1()
                    .min_w_0()
                    .tooltip(components::tooltip(strings.thread_picker_hint))
                    .child(self.select_control(
                        PickerKind::AiThread,
                        "ai.thread.trigger",
                        active_title,
                        thread_count_badge,
                        true,
                        items,
                        move |this, index, _window, cx| {
                            if let Some(target_id) = thread_ids.get(index) {
                                this.ai_select_thread(target_id.clone(), cx);
                            }
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(metrics.compact_control_height())
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        components::icon_only_button(Icon::Plus, metrics)
                            .id("ai.thread.new")
                            .debug_selector(|| "ai.thread.new".to_owned())
                            .tooltip(components::tooltip(strings.new_chat))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                let _ = this.ai_new_thread(cx);
                            })),
                    )
                    .child(
                        components::icon_only_button(Icon::More, metrics)
                            .id("ai.more")
                            .debug_selector(|| "ai.more".to_owned())
                            .tooltip(components::tooltip(strings.conversation_actions))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.toggle_picker(PickerKind::AiMore, more_count, window, cx);
                            })),
                    )
                    .children(self.picker_popover(
                        PickerKind::AiMore,
                        more_items,
                        move |this, index, _window, cx| match more_actions.get(index) {
                            Some(AiMoreAction::Rename) => this.ai_start_rename_thread(cx),
                            Some(AiMoreAction::Delete) => {
                                this.ai_panel.pending_delete_thread = Some(delete_target.clone());
                                this.ai_panel.renaming_thread = None;
                                this.ai_panel.pending_clear = false;
                                cx.notify();
                            }
                            Some(AiMoreAction::Clear) => {
                                this.ai_panel.pending_clear = true;
                                cx.notify();
                            }
                            Some(AiMoreAction::SendOnEnter) => {
                                this.set_ai_send_on_enter(!this.ai_send_on_enter, cx);
                            }
                            Some(AiMoreAction::Settings) => this.open_ai_provider_settings(cx),
                            None => {}
                        },
                        cx,
                    )),
            )
    }

    /// Inline rename bar for the active conversation thread (R4).
    fn ai_thread_rename_bar(&self, field: gpui::Entity<TextField>, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .debug_selector(|| "ai.thread.rename_bar".to_owned())
            .child(div().flex_1().min_w_0().child(field))
            .child(
                components::compact_button(strings.save, Variant::Primary, metrics)
                    .flex_none()
                    .id("ai.thread.rename.save")
                    .debug_selector(|| "ai.thread.rename.save".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_commit_rename_thread(cx);
                    })),
            )
            .child(
                components::compact_button(strings.cancel, Variant::Ghost, metrics)
                    .flex_none()
                    .id("ai.thread.rename.cancel")
                    .debug_selector(|| "ai.thread.rename.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_panel.renaming_thread = None;
                        cx.notify();
                    })),
            )
    }

    /// Inline confirmation banner before deleting the active conversation thread (R4).
    fn ai_thread_delete_confirm_bar(&self, conv_id: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let target = conv_id.to_owned();
        components::banner(Tone::Danger, metrics)
            .debug_selector(|| "ai.thread.delete_confirm_bar".to_owned())
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .whitespace_normal()
                    .child(strings.delete_thread_prompt),
            )
            .child(
                components::compact_button(strings.delete_thread_confirm, Variant::Danger, metrics)
                    .flex_none()
                    .id("ai.thread.delete.confirm")
                    .debug_selector(|| "ai.thread.delete.confirm".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_delete_thread(&target, cx);
                    })),
            )
            .child(
                components::compact_button(strings.cancel, Variant::Ghost, metrics)
                    .flex_none()
                    .id("ai.thread.delete.cancel")
                    .debug_selector(|| "ai.thread.delete.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_panel.pending_delete_thread = None;
                        cx.notify();
                    })),
            )
    }

    /// The composer card's bottom row: attach on the left, the model in a quiet
    /// drop-down, and Send (or Stop) on the right. It sits inside the card, so the
    /// panel spends no row of its own on it (R4, R5).
    fn ai_composer_bar(&self, action_button: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::TIGHT))
            .pb(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "ai.toolbar".to_owned())
            .child(self.ai_attach_button(cx));

        if self.ai_providers.providers().is_empty() {
            // Nothing can answer yet: the place of the model is the way to set one up,
            // and its tooltip says why.
            bar = bar.child(
                div()
                    .id("ai.no_providers")
                    .debug_selector(|| "ai.no_providers".to_owned())
                    .flex()
                    .min_w_0()
                    .tooltip(components::tooltip(strings.no_providers))
                    .child(
                        components::icon_label_button_sized(
                            Icon::Sparkle,
                            strings.configure_model,
                            Variant::Ghost,
                            ButtonSize::Compact,
                            metrics,
                        )
                        .flex_shrink()
                        .min_w_0()
                        .id("ai.open_settings")
                        .debug_selector(|| "ai.open_settings".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.open_ai_provider_settings(cx);
                            },
                        )),
                    ),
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
            bar = bar.child(
                div()
                    .flex_shrink()
                    .min_w_0()
                    .max_w(relative(AI_MODEL_SHARE))
                    .child(self.select_control_styled(
                        PickerKind::AiProvider,
                        "ai.provider.trigger",
                        label,
                        model,
                        true,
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
                    )),
            );
        }
        bar.child(div().flex_1()).child(action_button)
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

    /// What an empty conversation shows: a centered Sparkle emblem, concise privacy
    /// reassurance, an optional one-click failed-command diagnosis card when the active
    /// terminal's last command failed, and three starter prompt cards.
    fn ai_empty_state(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mut prompts = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(metrics.scale(AI_EMPTY_PROMPTS_MAX_WIDTH))
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .mt(metrics.scale(spacing::TIGHT));

        // Contextual quick action when the active terminal's latest completed command failed.
        let latest_failed = self
            .active_pane()
            .filter(|_| self.shows_terminal(self.workspace.destination()))
            .and_then(|pane| {
                let pane_ref = pane.read(cx);
                let cwd = pane_ref.directory();
                let (_, blocks) = pane_ref.recent_command_blocks(10);
                blocks.rev().find_map(|block| match block.status {
                    BlockStatus::Exited(code) if code != 0 => {
                        let cmd_preview = block
                            .command
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("")
                            .to_owned();
                        (!cmd_preview.is_empty()).then_some((
                            block.id,
                            code,
                            cmd_preview,
                            cwd.clone(),
                        ))
                    }
                    _ => None,
                })
            });
        if let Some((block_id, exit_code, cmd_preview, cwd)) = latest_failed {
            let title = copy::fill(
                strings.diagnose_failed_title,
                &[("code", &exit_code.to_string())],
            );
            let hover_bg = theme::swatch(palette::DANGER_TINT);
            prompts = prompts.child(
                div()
                    .id("ai.empty.diagnose_failed")
                    .debug_selector(|| "ai.empty.diagnose_failed".to_owned())
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::SNUG))
                    .py(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::faded(theme::swatch(palette::DANGER), 0.45))
                    .bg(theme::swatch(palette::DANGER_TINT))
                    .cursor_pointer()
                    .hover(move |style| {
                        style
                            .bg(hover_bg)
                            .border_color(theme::swatch(palette::DANGER))
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_diagnose_command_block(block_id, cwd.clone(), cx);
                    }))
                    .child(
                        icons::icon(
                            Icon::AlertCircle,
                            metrics.small_icon_size(),
                            theme::swatch(palette::DANGER),
                        )
                        .flex_none()
                        .mt(metrics.scale(spacing::HAIRLINE)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::swatch(palette::DANGER))
                                    .truncate()
                                    .child(SharedString::from(title)),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .truncate()
                                    .child(SharedString::from(cmd_preview)),
                            ),
                    ),
            );
        }
        for (idx, example) in [
            strings.example_one,
            strings.example_two,
            strings.example_three,
        ]
        .into_iter()
        .enumerate()
        {
            let hover_bg = theme::swatch(palette::RAISED);
            let hover_border = theme::faded(theme::swatch(palette::ACCENT), 0.5);
            prompts = prompts.child(
                div()
                    .id(("ai.example", idx))
                    .debug_selector(move || format!("ai.example.{idx}"))
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::SNUG))
                    .py(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::CANVAS))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg).border_color(hover_border))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.ai_use_example(example, window, cx);
                    }))
                    .child(
                        icons::icon(
                            Icon::Sparkle,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )
                        .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .whitespace_normal()
                            .child(example),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::LOOSE))
            .debug_selector(|| "ai.empty_chat".to_owned())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(metrics.scale(AI_EMPTY_EMBLEM_SIZE))
                    .rounded(px(radius::XLARGE))
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .child(icons::icon(
                        Icon::Sparkle,
                        metrics.scale(AI_EMPTY_EMBLEM_ICON_SIZE),
                        theme::swatch(palette::ACCENT_ON_TINT),
                    )),
            )
            .child(
                div()
                    .w_full()
                    .max_w(metrics.scale(AI_EMPTY_COPY_MAX_WIDTH))
                    .min_w_0()
                    .text_center()
                    .whitespace_normal()
                    .text_size(metrics.title_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.empty_title),
            )
            .child(
                div()
                    .w_full()
                    .max_w(metrics.scale(AI_EMPTY_COPY_MAX_WIDTH))
                    .min_w_0()
                    .text_center()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .child(strings.empty_chat),
            )
            .child(prompts)
    }

    /// Attaches a failed command block (with cwd) and sends a diagnosis prompt.
    fn ai_diagnose_command_block(
        &mut self,
        block_id: CommandBlockId,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled || self.ai_panel.is_streaming() {
            return;
        }
        let Some(block) = self
            .active_pane()
            .and_then(|pane| pane.read(cx).command_block(block_id))
        else {
            return;
        };
        let exit_code = match block.status {
            BlockStatus::Exited(code) => Some(code),
            BlockStatus::Running | BlockStatus::Unknown => None,
        };
        self.ai_attach_command_block(
            CommandBlockContext {
                command: block.command,
                output: block.output,
                exit_code,
                cwd,
            },
            cx,
        );
        let prompt = copy::ai_for(self.workspace.locale()).diagnose_failed_prompt;
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            area.update(cx, |area, cx| area.replace_all(prompt, cx));
        }
        if !self.ai_providers.providers().is_empty() {
            self.ai_send_prompt(cx);
        } else {
            cx.notify();
        }
    }

    /// The reply still arriving, drawn as the assistant's message is drawn.
    fn ai_streaming_bubble(&self, stream: &AiStreamState, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let thinking_only = !stream.thinking.trim().is_empty() && stream.partial.trim().is_empty();
        let status_label = if thinking_only {
            strings.thinking_progress
        } else {
            strings.streaming
        };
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
                            .child(status_label),
                    )
                    .child(components::loading_indicator(metrics)),
            );
        if !stream.thinking.trim().is_empty() {
            let expanded = stream.thinking_expanded || thinking_only;
            let chevron = if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let mut disclosure = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .border_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                .bg(theme::swatch(palette::RAISED))
                .debug_selector(|| "ai.stream.thinking".to_owned())
                .child(
                    div()
                        .id("ai.stream.thinking.toggle")
                        .debug_selector(|| "ai.stream.thinking.toggle".to_owned())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .cursor_pointer()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .hover(|style| style.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            if let Some(active) = this.ai_panel.stream.as_mut() {
                                active.thinking_expanded = !active.thinking_expanded;
                                cx.notify();
                            }
                        }))
                        .child(icons::icon(
                            chevron,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
                        .child(strings.thinking_label),
                );
            if expanded {
                disclosure = disclosure.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(AI_THINKING_MAX_HEIGHT))
                        .overflow_hidden()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(stream.thinking.clone())),
                );
            }
            bubble = bubble.child(disclosure);
        }
        if !stream.partial.trim().is_empty() {
            let blocks = stream.parsed_partial();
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

    /// The composer's attach button - a `+` named by its tooltip - with its grouped
    /// context popover (R5).
    fn ai_attach_button(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let items = if self.picker_is_open(PickerKind::AiAttach) {
            self.ai_attach_items(cx).0
        } else {
            Vec::new()
        };
        div()
            .relative()
            .flex()
            .flex_none()
            .child(
                components::icon_only_button(Icon::Plus, metrics)
                    .id("ai.attach.trigger")
                    .debug_selector(|| "ai.attach.trigger".to_owned())
                    .tooltip(components::tooltip(strings.attach_hint))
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
            ))
    }

    /// Clickable attached context chips (with inline content/size preview) and
    /// removable controls, rendered inside the top of the composer card when non-empty.
    fn ai_context_chips_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.ai_panel.context.is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mut row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "ai.context.chips".to_owned());
        for (idx, chip) in self.ai_panel.context.chips().iter().enumerate() {
            let selected = self.ai_panel.preview_chip == Some(idx);
            let border = if selected {
                palette::ACCENT
            } else {
                palette::BORDER
            };
            let bg = if selected {
                palette::ACCENT_TINT
            } else {
                palette::RAISED
            };
            row = row.child(
                div()
                    .id(("ai.chip.body", idx))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .max_w_full()
                    .gap(metrics.scale(spacing::HALF))
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(border))
                    .bg(theme::swatch(bg))
                    .cursor_pointer()
                    .tooltip(components::tooltip(strings.chip_preview_hint))
                    .debug_selector(move || format!("ai.chip.{idx}"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_panel.preview_chip = if this.ai_panel.preview_chip == Some(idx) {
                            None
                        } else {
                            Some(idx)
                        };
                        cx.notify();
                    }))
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
                                cx.stop_propagation();
                                this.ai_remove_context_chip(idx, cx);
                            }))
                            .child("×"),
                    ),
            );
        }

        let mut container = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .px(metrics.scale(spacing::TIGHT))
            .pt(metrics.scale(spacing::TIGHT))
            .pb(metrics.scale(spacing::HALF))
            .border_b_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .child(row);

        if let Some(preview_idx) = self.ai_panel.preview_chip
            && let Some(chip) = self.ai_panel.context.chips().get(preview_idx)
        {
            let rendered = chip.render_block();
            let char_count = rendered.chars().count();
            let line_count = rendered.lines().count().max(1);
            let excerpt = if char_count > AI_CHIP_PREVIEW_MAX_CHARS {
                let mut taken: String = rendered.chars().take(AI_CHIP_PREVIEW_MAX_CHARS).collect();
                taken.push('…');
                taken
            } else {
                rendered
            };
            let size_label = copy::fill(
                strings.chip_preview_size,
                &[
                    ("chars", &char_count.to_string()),
                    ("lines", &line_count.to_string()),
                ],
            );
            container = container.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .p(metrics.scale(spacing::HALF))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::RAISED))
                    .debug_selector(|| "ai.chip.preview_card".to_owned())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(chip.summary_label())),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .debug_selector(|| "ai.chip.preview.size".to_owned())
                                    .child(SharedString::from(size_label)),
                            )
                            .child(
                                components::icon_only_button(Icon::Close, metrics)
                                    .flex_none()
                                    .id("ai.chip.preview.close")
                                    .debug_selector(|| "ai.chip.preview.close".to_owned())
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.ai_panel.preview_chip = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("ai.chip.preview.body")
                            .w_full()
                            .min_w_0()
                            .max_h(metrics.scale(AI_CHIP_PREVIEW_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .child(SharedString::from(excerpt)),
                    ),
            );
        }

        container = container.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "ai.privacy_hint".to_owned())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(
                    icons::icon(
                        Icon::Info,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    )
                    .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(strings.context_privacy_hint),
                ),
        );

        Some(container)
    }

    /// Grouped choices of the `+ Attach` menu: Terminal, Recent commands, and
    /// Runbook notes (R5). Terminal entries are disabled with a clear tooltip in
    /// standalone modal mode / when no active terminal session exists.
    fn ai_attach_items(&self, cx: &App) -> (Vec<PickerItem>, Vec<AiAttachAction>) {
        let strings = copy::ai_for(self.workspace.locale());
        let has_active_terminal =
            self.active_pane().is_some() && self.shows_terminal(self.workspace.destination());
        let has_active_host = has_active_terminal
            && self
                .active_session_host_and_group()
                .0
                .and_then(|id| self.book.connection(id))
                .is_some();

        let mut items = Vec::new();
        let mut actions = Vec::new();

        // Group 1: Terminal
        let mut sel_item = PickerItem::new("ai.attach.selection", strings.attach_menu_selection)
            .group(strings.attach_group_terminal)
            .icon(Icon::Terminal)
            .enabled(has_active_terminal);
        sel_item = if has_active_terminal {
            sel_item.detail(strings.attach_menu_selection_detail)
        } else {
            sel_item
                .detail(strings.attach_requires_terminal)
                .tooltip(strings.attach_requires_terminal)
        };
        items.push(sel_item);
        actions.push(if has_active_terminal {
            AiAttachAction::Selection
        } else {
            AiAttachAction::Disabled
        });

        let mut recent_item =
            PickerItem::new("ai.attach.recent_output", strings.attach_menu_recent_output)
                .group(strings.attach_group_terminal)
                .icon(Icon::Rows)
                .enabled(has_active_terminal);
        recent_item = if has_active_terminal {
            recent_item.detail(strings.attach_menu_recent_output_detail)
        } else {
            recent_item
                .detail(strings.attach_requires_terminal)
                .tooltip(strings.attach_requires_terminal)
        };
        items.push(recent_item);
        actions.push(if has_active_terminal {
            AiAttachAction::RecentOutput
        } else {
            AiAttachAction::Disabled
        });

        let mut host_item = PickerItem::new("ai.attach.host", strings.attach_menu_host)
            .group(strings.attach_group_terminal)
            .icon(Icon::Server)
            .enabled(has_active_host);
        host_item = if has_active_host {
            host_item.detail(strings.attach_menu_host_detail)
        } else if !has_active_terminal {
            host_item
                .detail(strings.attach_requires_terminal)
                .tooltip(strings.attach_requires_terminal)
        } else {
            host_item
                .detail(strings.no_host_toast)
                .tooltip(strings.no_host_toast)
        };
        items.push(host_item);
        actions.push(if has_active_host {
            AiAttachAction::HostMetadata
        } else {
            AiAttachAction::Disabled
        });

        // Group 2: Recent commands
        if let Some(pane) = self.active_pane().filter(|_| has_active_terminal) {
            let (_, blocks) = pane.read(cx).recent_command_blocks(AI_ATTACH_BLOCKS);
            let mut added_blocks = 0usize;
            for (idx, block) in blocks.rev().enumerate() {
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
                    .group(strings.attach_group_commands)
                    .icon(Icon::Play)
                    .badge(status, tone);
                if let Some(duration) = block.duration {
                    item = item.detail(block_duration(duration));
                }
                items.push(item);
                actions.push(AiAttachAction::CommandBlock(block.id));
                added_blocks += 1;
            }
            if added_blocks == 0 {
                items.push(
                    PickerItem::new("ai.block_picker.empty", strings.no_command_blocks)
                        .group(strings.attach_group_commands)
                        .icon(Icon::Info)
                        .enabled(false),
                );
                actions.push(AiAttachAction::Disabled);
            }
        } else {
            items.push(
                PickerItem::new(
                    "ai.block_picker.no_terminal",
                    strings.attach_requires_terminal,
                )
                .group(strings.attach_group_commands)
                .icon(Icon::Info)
                .tooltip(strings.attach_requires_terminal)
                .enabled(false),
            );
            actions.push(AiAttachAction::Disabled);
        }

        // Group 3: Runbook notes (only when Notes module is enabled — R1, R5)
        if self.notes_enabled {
            let mut notes: Vec<(usize, &shellune_core::Note)> =
                self.notes.notes().iter().enumerate().collect();
            notes.sort_by_key(|(_, note)| std::cmp::Reverse(note.updated_unix()));
            if notes.is_empty() {
                items.push(
                    PickerItem::new("ai.attach.notes.empty", strings.no_notes_to_attach)
                        .group(strings.attach_group_notes)
                        .icon(Icon::File)
                        .enabled(false),
                );
                actions.push(AiAttachAction::Disabled);
            } else {
                for (n, note) in notes {
                    let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
                    let detail = if note.tags().is_empty() {
                        None
                    } else {
                        Some(
                            note.tags()
                                .iter()
                                .map(|tag| format!("#{tag}"))
                                .collect::<Vec<_>>()
                                .join(" "),
                        )
                    };
                    let mut item =
                        PickerItem::new(format!("ai.attach.note.{n}"), note.title().to_owned())
                            .group(strings.attach_group_notes)
                            .icon(Icon::File)
                            .badge(scope_label, scope_tone);
                    if let Some(detail) = detail {
                        item = item.detail(detail);
                    }
                    items.push(item);
                    actions.push(AiAttachAction::Note(note.id()));
                }
            }
        }

        (items, actions)
    }

    /// Takes the attach menu's row `index`.
    fn ai_attach_pick(&mut self, index: usize, cx: &mut Context<Self>) {
        let (_, mut actions) = self.ai_attach_items(cx);
        if index >= actions.len() {
            return;
        }
        match actions.swap_remove(index) {
            AiAttachAction::Selection => self.ai_attach_active_selection(cx),
            AiAttachAction::RecentOutput => self.ai_attach_recent_terminal_output(cx),
            AiAttachAction::HostMetadata => self.ai_attach_active_host_metadata(cx),
            AiAttachAction::CommandBlock(id) => {
                if let Some((block, cwd)) = self.active_pane().and_then(|pane| {
                    let pane_ref = pane.read(cx);
                    let cwd = pane_ref.directory();
                    pane_ref.command_block(id).map(|b| (b, cwd))
                }) {
                    let exit_code = match block.status {
                        BlockStatus::Exited(code) => Some(code),
                        BlockStatus::Running | BlockStatus::Unknown => None,
                    };
                    self.ai_attach_command_block(
                        CommandBlockContext {
                            command: block.command,
                            output: block.output,
                            exit_code,
                            cwd,
                        },
                        cx,
                    );
                }
            }
            AiAttachAction::Note(note_id) => self.ai_attach_note_inline(note_id, cx),
            AiAttachAction::Disabled => {}
        }
    }

    /// The prompt, `/` slash command popover, Send or Stop, and the live send-key
    /// hints. Stop belongs to the conversation the reply streams into; elsewhere
    /// Send says it waits (R2, R4).
    fn ai_composer(&self, conversation: &str, has_provider: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let has_text = self
            .ai_panel
            .prompt
            .as_ref()
            .is_some_and(|area| !area.read(cx).text().trim().is_empty());
        let slash_matches = self.ai_slash_matches(cx);
        let slash_open = !slash_matches.is_empty();
        let slash_marked = self
            .ai_panel
            .slash_highlight
            .min(slash_matches.len().saturating_sub(1));

        let slash_popover = slash_open.then(|| {
            let mut menu = div()
                .id("ai.slash_menu")
                .debug_selector(|| "ai.slash_menu".to_owned())
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(AI_SLASH_MENU_MAX_HEIGHT))
                .overflow_y_scroll()
                .gap(px(components::HAIRLINE_WIDTH))
                .p(metrics.scale(spacing::HALF))
                .rounded(px(radius::MEDIUM))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .bg(theme::swatch(palette::OVERLAY));
            let hover = theme::swatch(palette::SURFACE_HOVER);
            for (idx, cmd) in slash_matches.iter().copied().enumerate() {
                let selected = idx == slash_marked;
                let selector = format!("ai.slash.{}", cmd.name);
                menu = menu.child(
                    div()
                        .id(("ai.slash.item", idx))
                        .debug_selector(move || selector.clone())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HALF))
                        .rounded(px(radius::SMALL))
                        .cursor_pointer()
                        .when(selected, |row| {
                            row.bg(theme::swatch(palette::SURFACE_SELECTED))
                        })
                        .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.ai_apply_slash_command(cmd, window, cx);
                        }))
                        .child(
                            div()
                                .flex_none()
                                .font_family(crate::app::terminal::monospace_family())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::ACCENT))
                                .child(format!("/{}", cmd.name)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(cmd.desc),
                        ),
                );
            }
            menu
        });

        let elsewhere = self.ai_panel.streaming_elsewhere(conversation);
        let action_button = if self.ai_panel.is_streaming() && !elsewhere {
            components::variant_icon_button(
                Icon::Stop,
                Variant::Danger,
                ControlState::Resting,
                metrics,
            )
            .id("ai.cancel")
            .debug_selector(|| "ai.cancel".to_owned())
            .tooltip(components::tooltip(strings.stop))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.ai_cancel_stream(cx);
            }))
        } else {
            let blocked = self.ai_send_blocked(conversation, has_provider, has_text);
            let state = if blocked.is_some() {
                ControlState::Disabled
            } else {
                ControlState::Resting
            };
            let send = components::primary_icon_button_with_state(Icon::ArrowUp, state, metrics)
                .id("ai.send")
                .debug_selector(|| "ai.send".to_owned());
            match blocked {
                Some(reason) => send.tooltip(components::tooltip(reason)),
                None => send
                    .tooltip(components::tooltip(self.ai_send_shortcut_tooltip()))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_send_prompt(cx);
                    })),
            }
        };

        let mut card = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .rounded(px(radius::LARGE))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .bg(theme::swatch(palette::CANVAS))
            .children(self.ai_context_chips_section(cx));
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .min_h(metrics.scale(AI_COMPOSER_MIN_HEIGHT))
                    .child(area.clone()),
            );
        }
        card = card.child(self.ai_composer_bar(action_button, cx));

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "ai.composer".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let modifiers = &event.keystroke.modifiers;
                let matches = this.ai_slash_matches(cx);
                if !matches.is_empty() && modifiers.number_of_modifiers() == 0 {
                    match event.keystroke.key.as_str() {
                        "down" => {
                            let last = matches.len().saturating_sub(1);
                            this.ai_panel.slash_highlight =
                                (this.ai_panel.slash_highlight + 1).min(last);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        "up" => {
                            this.ai_panel.slash_highlight =
                                this.ai_panel.slash_highlight.saturating_sub(1);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        "enter" | "tab" => {
                            let idx = this
                                .ai_panel
                                .slash_highlight
                                .min(matches.len().saturating_sub(1));
                            this.ai_apply_slash_command(matches[idx], window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        "escape" => {
                            if let Some(area) = this.ai_panel.prompt.as_ref() {
                                this.ai_panel.slash_dismissed_text =
                                    Some(area.read(cx).text().to_owned());
                            }
                            this.ai_panel.slash_highlight = 0;
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        _ => {}
                    }
                }
                if event.keystroke.key == "enter" {
                    let mod_send = modifiers.number_of_modifiers() == 1 && modifiers.secondary();
                    let plain_enter = modifiers.number_of_modifiers() == 0;
                    if mod_send || (this.ai_send_on_enter && plain_enter) {
                        cx.stop_propagation();
                        this.ai_send_prompt(cx);
                    }
                }
            }))
            .children(slash_popover)
            .child(card)
    }

    /// Why Send cannot send now, or `None` when it can: another conversation is
    /// streaming, no provider is set up, or there is nothing to send.
    fn ai_send_blocked(
        &self,
        conversation: &str,
        has_provider: bool,
        has_text: bool,
    ) -> Option<&'static str> {
        let strings = copy::ai_for(self.workspace.locale());
        if self.ai_panel.streaming_elsewhere(conversation) {
            Some(strings.streaming_elsewhere)
        } else if !has_provider {
            Some(strings.send_needs_provider)
        } else if !has_text && self.ai_panel.context.is_empty() {
            Some(strings.send_needs_text)
        } else {
            None
        }
    }

    /// Hover tooltip for the Send button summarizing the active send/newline/slash shortcuts.
    fn ai_send_shortcut_tooltip(&self) -> String {
        let strings = copy::ai_for(self.workspace.locale());
        let (send_keys, newline_keys) = if self.ai_send_on_enter {
            let shift_enter = if cfg!(target_os = "macos") {
                "⇧↵"
            } else {
                "Shift+↵"
            };
            ("↵", shift_enter)
        } else {
            let mod_enter = if cfg!(target_os = "macos") {
                "⌘↵"
            } else {
                "Ctrl+↵"
            };
            (mod_enter, "↵")
        };
        format!(
            "{send_keys} {} · {newline_keys} {} · {}",
            strings.send_hint, strings.newline_hint, strings.slash_hint
        )
    }

    fn render_ai_message(
        &self,
        idx: usize,
        msg: &AiHistoryMessage,
        always_show_actions: bool,
        keyboard_on: bool,
        cx: &mut Context<Self>,
    ) -> Div {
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
        let content = SharedString::new(msg.content.as_str());
        let group = SharedString::from(format!("ai-msg-{idx}"));
        let timestamp = (msg.created_unix > 0)
            .then(|| copy::relative_time(msg.created_unix, now_unix(), locale));
        let streaming = self.ai_panel.is_streaming();
        let can_edit = !is_assistant && !streaming;

        // The head only says who wrote it and when; a reply's actions sit under it.
        let header = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .min_h(metrics.compact_control_height())
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(role_label),
            )
            .when_some(timestamp, |row, ts| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || format!("ai.msg.{idx}.time"))
                        .child(SharedString::from(ts)),
                )
            })
            .when(msg.cancelled, |row| {
                row.child(components::chip(
                    strings.cancelled_badge,
                    Tone::Warning,
                    metrics,
                ))
            })
            .child(div().flex_1())
            // The user's own words keep Edit (and Copy) in the head, always shown:
            // they are the only way to them, for the pointer and the keyboard alike.
            .when(!is_assistant, |row| {
                let copy_key = SharedString::from(format!("ai.msg.{idx}.copy"));
                let is_copied = self.is_copied_feedback(copy_key.as_ref());
                let copied = content.clone();
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .when(can_edit, |tools| {
                            tools.child(
                                components::icon_only_button(Icon::Pencil, metrics)
                                    .id(("ai.msg.edit", idx))
                                    .debug_selector(move || format!("ai.msg.{idx}.edit"))
                                    .tooltip(components::tooltip(strings.edit_and_resend))
                                    .on_click(cx.listener(move |this, _event, window, cx| {
                                        cx.stop_propagation();
                                        this.ai_start_edit_turn(idx, window, cx);
                                    })),
                            )
                        })
                        .child(
                            if is_copied {
                                components::done_icon_button(metrics)
                            } else {
                                components::icon_only_button(Icon::Copy, metrics)
                            }
                            .id(("ai.msg.copy", idx))
                            .debug_selector(move || format!("ai.msg.{idx}.copy"))
                            .tooltip(components::tooltip(if is_copied {
                                shared.copied_short
                            } else {
                                strings.copy_message
                            }))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        copied.to_string(),
                                        copy_key.clone(),
                                        cx,
                                    );
                                },
                            )),
                        ),
                )
            });

        let mut bubble = ai_bubble(is_assistant, metrics)
            .group(group.clone())
            .debug_selector(move || format!("ai.msg.{idx}"))
            .child(header);

        if !is_assistant {
            if !msg.context_labels.is_empty() {
                let mut pills = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(move || format!("ai.msg.{idx}.context"));
                for (cidx, label) in msg.context_labels.iter().enumerate() {
                    pills = pills.child(
                        components::tag(label.clone(), metrics)
                            .debug_selector(move || format!("ai.msg.{idx}.ctx.{cidx}")),
                    );
                }
                bubble = bubble.child(pills);
            }
            let user_md_opts = MarkdownOptions::new(format!("ai.msg.{idx}"), locale)
                .with_selection(self.markdown_selection.clone());
            return ai_bubble_row(false).child(
                bubble.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.body_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(selectable_plain_text(
                            format!("ai.msg.{idx}.text"),
                            content.as_ref(),
                            &user_md_opts,
                        )),
                ),
            );
        }

        // Collapsible thought process block for reasoning models, when present in memory.
        let conv_id_for_thinking = self.ai_conversation_id();
        if let Some(thinking_text) = self
            .ai_panel
            .turn_thinking
            .get(&(conv_id_for_thinking.clone(), idx))
            .cloned()
        {
            let expanded = self
                .ai_panel
                .thinking_expanded
                .get(&(conv_id_for_thinking.clone(), idx))
                .copied()
                .unwrap_or(false);
            let chevron = if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let toggle_conv = conv_id_for_thinking.clone();
            let mut disclosure = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .border_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                .bg(theme::swatch(palette::RAISED))
                .debug_selector(move || format!("ai.msg.{idx}.thinking"))
                .child(
                    div()
                        .id(("ai.msg.thinking.toggle", idx))
                        .debug_selector(move || format!("ai.msg.{idx}.thinking.toggle"))
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .cursor_pointer()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .hover(|style| style.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let key = (toggle_conv.clone(), idx);
                            let entry = this.ai_panel.thinking_expanded.entry(key).or_insert(false);
                            *entry = !*entry;
                            cx.notify();
                        }))
                        .child(icons::icon(
                            chevron,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
                        .child(strings.thinking_label),
                );
            if expanded {
                let think_opts = MarkdownOptions::new(format!("ai.msg.{idx}.think"), locale)
                    .with_selection(self.markdown_selection.clone());
                disclosure = disclosure.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(selectable_plain_text(
                            format!("ai.msg.{idx}.thinking.body"),
                            &thinking_text,
                            &think_opts,
                        )),
                );
            }
            bubble = bubble.child(disclosure);
        }

        // The reply as Markdown: each code block once, where it was written, with
        // Copy, Insert and Run (Run always behind the terminal's confirmation).
        let blocks = parse_markdown_cached(&content);
        let options = self.markdown_options(format!("ai.msg.{idx}"), cx);
        bubble = bubble.child(render_markdown(&blocks, &options, metrics));
        let can_regenerate = !msg.cancelled && !streaming;
        bubble = bubble.child(self.ai_reply_actions(
            idx,
            content,
            can_regenerate,
            always_show_actions,
            cx,
        ));
        // A reply is told from the user's words by a thin rule down its left edge,
        // beside the whole width it takes; the reply the keyboard is on carries the
        // focus colour there. Only the colour changes, so moving the keyboard never
        // reflows a reply and the transcript does not jump (ADR-2).
        let edge = if keyboard_on {
            theme::swatch(palette::FOCUS_RING)
        } else {
            theme::faded(theme::swatch(palette::BORDER), 0.7)
        };
        let bubble = bubble
            .border_l_2()
            .border_color(edge)
            .pl(metrics.scale(spacing::TIGHT));
        ai_bubble_row(true).child(bubble.when(keyboard_on, |bubble| {
            // A marker of its own, so the bubble keeps answering to `ai.msg.N`.
            bubble.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_0()
                    .debug_selector(move || format!("ai.msg.{idx}.keyboard")),
            )
        }))
    }

    /// Whether the actions under reply `idx` are shown without the pointer on it: on
    /// the last reply, on the one the keyboard is on, and on one whose menu is open.
    fn ai_reply_actions_pinned(
        &self,
        idx: usize,
        last_reply: Option<usize>,
        keyboard: Option<usize>,
    ) -> bool {
        last_reply == Some(idx)
            || keyboard == Some(idx)
            || self.picker_is_open(PickerKind::AiSaveNote(idx))
            || self.picker_is_open(PickerKind::AiReplyActions(idx))
    }

    /// The assistant replies of the conversation on screen, by message index.
    fn ai_reply_indices(&self) -> Vec<usize> {
        let conv_id = self.ai_conversation_id();
        self.ai_history
            .get(&conv_id)
            .map(|conv| {
                conv.messages
                    .iter()
                    .enumerate()
                    .filter(|(_, msg)| msg.role == AiMessageRole::Assistant)
                    .map(|(idx, _)| idx)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The reply the keyboard is on: the one it moved to, else the last one. Only
    /// while the transcript has the keys.
    fn ai_keyboard_reply(&self) -> Option<usize> {
        if !self.ai_panel.transcript_has_keys {
            return None;
        }
        let replies = self.ai_reply_indices();
        self.ai_keyboard_reply_in(&replies)
            .or_else(|| replies.last().copied())
    }

    /// The reply the keyboard moved to, if it is one of `replies` of the
    /// conversation on screen; a reply chosen in another conversation is not.
    fn ai_keyboard_reply_in(&self, replies: &[usize]) -> Option<usize> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .keyboard_reply
            .as_ref()
            .filter(|(conversation, idx)| *conversation == conv_id && replies.contains(idx))
            .map(|(_, idx)| *idx)
    }

    /// The keys the transcript answers for its replies: ↑/↓ move between replies and
    /// Enter opens every action of the one the keyboard is on. Returns whether the key
    /// was used.
    fn ai_transcript_reply_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let replies = self.ai_reply_indices();
        let Some(&last) = replies.last() else {
            return false;
        };
        let current = self.ai_keyboard_reply_in(&replies).unwrap_or(last);
        let conv_id = self.ai_conversation_id();
        let position = replies
            .iter()
            .position(|idx| *idx == current)
            .unwrap_or(replies.len() - 1);
        match key {
            "up" | "down" => {
                let next = if key == "up" {
                    position.saturating_sub(1)
                } else {
                    (position + 1).min(replies.len() - 1)
                };
                let target = replies[next];
                self.ai_panel.keyboard_reply = Some((conv_id, target));
                // The transcript's children are its messages, in order.
                self.ai_panel.scroll.scroll_to_item(target);
                cx.notify();
                true
            }
            "enter" => {
                self.ai_panel.keyboard_reply = Some((conv_id, current));
                let count = self.ai_reply_menu_items(current, cx).0.len();
                self.toggle_picker(PickerKind::AiReplyActions(current), count, window, cx);
                true
            }
            _ => false,
        }
    }

    /// The row under a reply: copy, regenerate and save to a note. It is shown on
    /// the last reply, under the pointer, and on the reply the keyboard or an open
    /// menu is on; otherwise it keeps its room so the transcript does not jump.
    fn ai_reply_actions(
        &self,
        idx: usize,
        content: SharedString,
        can_regenerate: bool,
        pinned: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::shared_for(locale);
        let group = SharedString::from(format!("ai-msg-{idx}"));
        let copy_key = SharedString::from(format!("ai.msg.{idx}.copy"));
        let is_copied = self.is_copied_feedback(copy_key.as_ref());
        let copied = content.clone();
        let save_kind = PickerKind::AiSaveNote(idx);
        let menu_kind = PickerKind::AiReplyActions(idx);

        let mut row = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .mt(metrics.scale(spacing::HAIRLINE))
            .h(metrics.compact_control_height())
            .debug_selector(move || format!("ai.msg.{idx}.actions"))
            .when(!pinned, |row| {
                row.opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
            })
            .child(
                if is_copied {
                    components::done_icon_button(metrics)
                } else {
                    components::icon_only_button(Icon::Copy, metrics)
                }
                .id(("ai.msg.copy", idx))
                .debug_selector(move || format!("ai.msg.{idx}.copy"))
                .tooltip(components::tooltip(if is_copied {
                    shared.copied_short
                } else {
                    strings.copy_reply
                }))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.copy_text_with_feedback(copied.to_string(), copy_key.clone(), cx);
                })),
            )
            .when(can_regenerate, |row| {
                row.child(
                    components::icon_only_button(Icon::Refresh, metrics)
                        .id(("ai.msg.regenerate", idx))
                        .debug_selector(move || format!("ai.msg.{idx}.regenerate"))
                        .tooltip(components::tooltip(strings.regenerate))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.ai_regenerate_message(idx, cx);
                        })),
                )
            });

        if self.notes_enabled {
            let saved = self.is_copied_feedback(&format!("ai.msg.{idx}.saved"));
            let (items, actions) = if self.picker_is_open(save_kind) {
                self.ai_save_items(idx, &content)
            } else {
                (Vec::new(), Vec::new())
            };
            let body = content.clone();
            // Saving to a note is not something every reply needs, so it waits in the
            // reply's More menu instead of a labelled button under each one (ADR-2).
            let more = if saved {
                components::done_icon_button(metrics)
            } else {
                components::icon_only_button(Icon::More, metrics)
            }
            .id(("ai.msg.more", idx))
            .debug_selector(move || format!("ai.msg.{idx}.more"))
            .tooltip(components::tooltip(if saved {
                strings.saved_short
            } else {
                strings.reply_more
            }))
            .on_click(cx.listener(move |this, _event, window, cx| {
                cx.stop_propagation();
                let count = this.ai_save_items(idx, &body).0.len();
                this.toggle_picker(save_kind, count, window, cx);
            }));
            row = row.child(div().relative().flex().flex_none().child(more).children(
                self.picker_popover(
                    save_kind,
                    items,
                    move |this, index, _window, cx| {
                        if let Some(&action) = actions.get(index) {
                            this.ai_save_reply(idx, action, cx);
                        }
                    },
                    cx,
                ),
            ));
        }

        let (menu_items, menu_actions) = if self.picker_is_open(menu_kind) {
            self.ai_reply_menu_items(idx, cx)
        } else {
            (Vec::new(), Vec::new())
        };
        row.children(self.picker_popover(
            menu_kind,
            menu_items,
            move |this, index, window, cx| {
                if let Some(&action) = menu_actions.get(index) {
                    this.ai_reply_menu_pick(idx, action, window, cx);
                }
            },
            cx,
        ))
    }

    /// The choices of a reply's save menu: a new note, reviewed in the editor first or
    /// saved at once, then every note it can be appended to, latest first (R3, R5).
    fn ai_save_items(&self, idx: usize, content: &str) -> (Vec<PickerItem>, Vec<AiSaveAction>) {
        let strings = copy::ai_for(self.workspace.locale());
        let mut items = vec![
            PickerItem::new(format!("ai.msg.{idx}.save_edit"), strings.save_note_edit)
                .icon(Icon::Pencil)
                .group(strings.save_group_new),
            PickerItem::new(format!("ai.msg.{idx}.save_new"), strings.save_note_now)
                .icon(Icon::Plus)
                .tooltip(ai_suggested_note_title(content))
                .group(strings.save_group_new),
        ];
        let mut actions = vec![AiSaveAction::Draft, AiSaveAction::Now];
        let (targets, ids) = self.ai_append_targets();
        if targets.is_empty() {
            items.push(
                PickerItem::new("ai.append.none", strings.no_notes_to_append)
                    .group(strings.append_group)
                    .enabled(false),
            );
            actions.push(AiSaveAction::Draft);
        } else {
            for (item, id) in targets.into_iter().zip(ids) {
                items.push(item.group(strings.append_group));
                actions.push(AiSaveAction::Append(id));
            }
        }
        (items, actions)
    }

    /// Saves reply `idx` the way `action` says, and marks its save button as done.
    fn ai_save_reply(&mut self, idx: usize, action: AiSaveAction, cx: &mut Context<Self>) {
        let Some(body) = self.ai_reply_text(idx) else {
            return;
        };
        let title = ai_suggested_note_title(&body);
        let saved = match action {
            AiSaveAction::Draft => {
                self.open_ai_reply_as_note_draft(title, body, cx);
                false
            }
            AiSaveAction::Now => self.save_ai_reply_as_note(title, body, cx).is_ok(),
            AiSaveAction::Append(id) => self.append_ai_reply_to_note(id, &body, cx).is_ok(),
        };
        if saved {
            self.mark_copied_feedback(format!("ai.msg.{idx}.saved"), cx);
        }
    }

    /// The text of message `idx` of the conversation on screen.
    fn ai_reply_text(&self, idx: usize) -> Option<String> {
        let conv_id = self.ai_conversation_id();
        self.ai_history
            .get(&conv_id)
            .and_then(|conv| conv.messages.get(idx))
            .map(|msg| msg.content.clone())
    }

    /// Every action of reply `idx` for the keyboard: its own, then each code block's
    /// copy, insert and run, grouped by block.
    fn ai_reply_menu_items(&self, idx: usize, cx: &App) -> (Vec<PickerItem>, Vec<AiReplyAction>) {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::shared_for(locale);
        let mut items = Vec::new();
        let mut actions = Vec::new();
        let Some(content) = self.ai_reply_text(idx) else {
            return (items, actions);
        };
        let reply = strings.reply_group;
        items.push(
            PickerItem::new(format!("ai.msg.{idx}.menu.copy"), strings.copy_reply)
                .icon(Icon::Copy)
                .group(reply),
        );
        actions.push(AiReplyAction::Copy);
        if self.notes_enabled {
            let has_notes = !self.notes.notes().is_empty();
            items.push(
                PickerItem::new(
                    format!("ai.msg.{idx}.menu.save_edit"),
                    strings.save_note_edit,
                )
                .icon(Icon::Pencil)
                .group(reply),
            );
            actions.push(AiReplyAction::Save(AiSaveAction::Draft));
            items.push(
                PickerItem::new(format!("ai.msg.{idx}.menu.save_new"), strings.save_note_now)
                    .icon(Icon::Plus)
                    .group(reply),
            );
            actions.push(AiReplyAction::Save(AiSaveAction::Now));
            let append = PickerItem::new(
                format!("ai.msg.{idx}.menu.append"),
                format!("{}…", strings.append_to_note),
            )
            .icon(Icon::File)
            .group(reply)
            .enabled(has_notes);
            // A row that cannot be taken says why in its own words, so the keyboard
            // reads the reason without a pointer to hover.
            items.push(if has_notes {
                append
            } else {
                append
                    .detail(strings.reply_menu_no_notes)
                    .tooltip(strings.no_notes_to_append)
            });
            actions.push(AiReplyAction::AppendMenu);
        }
        let streaming = self.ai_panel.is_streaming();
        let cancelled = self
            .ai_history
            .get(&self.ai_conversation_id())
            .and_then(|conv| conv.messages.get(idx))
            .is_some_and(|msg| msg.cancelled);
        if !streaming && !cancelled {
            items.push(
                PickerItem::new(format!("ai.msg.{idx}.menu.regenerate"), strings.regenerate)
                    .icon(Icon::Refresh)
                    .group(reply),
            );
            actions.push(AiReplyAction::Regenerate);
        }
        let live = self.ai_code_terminal_live(cx);
        let blocks = parse_markdown_cached(&content);
        let codes = blocks.iter().filter_map(|block| match block {
            MdBlock::Code(code) => Some(code),
            _ => None,
        });
        for (n, code) in codes.enumerate() {
            let language = code
                .language
                .clone()
                .unwrap_or_else(|| shared.code_plain.to_owned());
            let group = copy::fill(
                strings.code_block_group,
                &[("n", &(n + 1).to_string()), ("language", &language)],
            );
            let block = code.index;
            for (name, icon, label, action, enabled) in [
                (
                    "copy",
                    Icon::Copy,
                    shared.code_copy_hint,
                    CodeAction::Copy,
                    true,
                ),
                (
                    "insert",
                    Icon::Terminal,
                    shared.code_insert_hint,
                    CodeAction::Insert,
                    live,
                ),
                (
                    "run",
                    Icon::Play,
                    shared.code_run_hint,
                    CodeAction::Run,
                    live,
                ),
            ] {
                let item = PickerItem::new(format!("ai.msg.{idx}.menu.code.{block}.{name}"), label)
                    .icon(icon)
                    .group(group.clone())
                    .enabled(enabled);
                items.push(if enabled {
                    item
                } else {
                    item.detail(strings.reply_menu_no_terminal)
                        .tooltip(shared.code_no_terminal)
                });
                actions.push(AiReplyAction::Code(action, block));
            }
        }
        (items, actions)
    }

    /// Whether a code block's Insert and Run can reach a live terminal now.
    fn ai_code_terminal_live(&self, cx: &App) -> bool {
        self.shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live())
    }

    /// Does what a row of reply `idx`'s keyboard menu says.
    fn ai_reply_menu_pick(
        &mut self,
        idx: usize,
        action: AiReplyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = self.ai_reply_text(idx) else {
            return;
        };
        match action {
            AiReplyAction::Copy => {
                self.copy_text_with_feedback(content, format!("ai.msg.{idx}.copy"), cx);
            }
            AiReplyAction::Save(save) => self.ai_save_reply(idx, save, cx),
            AiReplyAction::AppendMenu => {
                let count = self.ai_save_items(idx, &content).0.len();
                self.toggle_picker(PickerKind::AiSaveNote(idx), count, window, cx);
            }
            AiReplyAction::Regenerate => self.ai_regenerate_message(idx, cx),
            AiReplyAction::Code(code_action, block) => {
                let blocks = parse_markdown_cached(&content);
                let Some(code) = blocks.iter().find_map(|candidate| match candidate {
                    MdBlock::Code(code) if code.index == block => Some(code.code.clone()),
                    _ => None,
                }) else {
                    return;
                };
                match code_action {
                    CodeAction::Copy => self.copy_text_with_feedback(
                        code,
                        format!("ai.msg.{idx}.code.copy.{block}"),
                        cx,
                    ),
                    CodeAction::Insert => {
                        self.stage_terminal_command_or_template(&code, false, false, cx)
                    }
                    CodeAction::Run => {
                        self.stage_terminal_command_or_template(&code, true, true, cx)
                    }
                    CodeAction::SaveSnippet => self.open_snippet_editor_prefilled(&code, cx),
                    CodeAction::SaveNote => {
                        self.open_note_draft_from_terminal_selection(code, cx);
                    }
                }
            }
        }
    }

    /// The notes a reply can be appended to, latest first, with scope badges (R5).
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
                let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
                (
                    PickerItem::new(format!("ai.append.target.{n}"), note.title().to_owned())
                        .detail(copy::relative_time(note.updated_unix(), now, locale))
                        .badge(scope_label, scope_tone)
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
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.cancel_test();
        }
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
                OPENAI_DEFAULT_BASE_URL,
                cx,
            )
        });
        let model = cx.new(|cx| {
            TextField::new(
                AiProviderPreset::OpenAi
                    .model_placeholder()
                    .unwrap_or(strings.field_model_placeholder),
                cx,
            )
        });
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
        self.ai_inline_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            id: None,
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            preset: AiProviderPreset::OpenAi,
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
                base_url: OPENAI_DEFAULT_BASE_URL.to_owned(),
                model: String::new(),
                clear_api_key: false,
                allow_insecure_http: false,
            },
            name_problem: None,
            base_url_problem: None,
            model_problem: None,
            problem: None,
            test_state: None,
            models_state: None,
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
        let preset = AiProviderPreset::infer(provider.protocol(), provider.base_url());
        let name =
            cx.new(|cx| TextField::with_text(strings.field_name_placeholder, provider.name(), cx));
        let base_url = cx.new(|cx| {
            TextField::with_text(strings.field_base_url_placeholder, provider.base_url(), cx)
        });
        let model = cx.new(|cx| {
            TextField::with_text(
                preset
                    .model_placeholder()
                    .unwrap_or(strings.field_model_placeholder),
                provider.model(),
                cx,
            )
        });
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
        self.ai_inline_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            id: Some(id),
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            preset,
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
            test_state: None,
            models_state: None,
        });
        cx.notify();
    }

    /// Applies one vendor preset to the open AI provider editor (R5).
    pub fn ai_provider_apply_preset(&mut self, preset: AiProviderPreset, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        let strings = copy::ai_for(self.workspace.locale());
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        editor.cancel_test();
        editor.test_state = None;
        editor.models_state = None;
        editor.preset = preset;
        if preset != AiProviderPreset::Custom {
            editor.protocol = preset.protocol();
        }
        if let Some(url) = preset.base_url() {
            let base_url = editor.base_url.clone();
            base_url.update(cx, |field, cx| field.set_text(url, cx));
        }
        let current_name = editor.name.read(cx).text().to_owned();
        if let Some(default_name) = preset.default_name()
            && AiProviderPreset::is_default_name(&current_name)
        {
            let name = editor.name.clone();
            name.update(cx, |field, cx| field.set_text(default_name, cx));
        }
        let model_hint = preset
            .model_placeholder()
            .unwrap_or(strings.field_model_placeholder);
        let model = editor.model.clone();
        model.update(cx, |field, cx| field.set_placeholder(model_hint, cx));
        cx.notify();
    }

    /// Switches the provider editor's protocol and updates Base URL only when the
    /// field is blank or still holds another protocol's built-in default URL (R5).
    pub fn ai_provider_select_protocol(&mut self, protocol: AiProtocol, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        editor.cancel_test();
        editor.test_state = None;
        editor.protocol = protocol;
        let current_url = editor.base_url.read(cx).text().to_owned();
        let next_url = if is_protocol_default_base_url(&current_url) {
            let default_url = default_base_url_for_protocol(protocol);
            let base_url = editor.base_url.clone();
            base_url.update(cx, |field, cx| field.set_text(default_url, cx));
            default_url.to_owned()
        } else {
            current_url
        };
        editor.preset = AiProviderPreset::infer(protocol, &next_url);
        cx.notify();
    }

    /// Queries the provider's `/models` endpoint in the background and shows
    /// discovered model ids below the Model field for one-click selection.
    pub fn fetch_ai_provider_models(&mut self, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        if let Some(AiModelsFetchState::Running { cancel, .. }) = editor.models_state.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        editor.base_url_problem = None;
        editor.problem = None;
        editor
            .base_url
            .update(cx, |field, cx| field.set_invalid(false, cx));

        let editor_gen = editor.generation;
        let id = editor.id;
        let protocol = editor.protocol;
        let base_url = editor.base_url.read(cx).text().to_owned();
        let raw_key = editor.api_key.read(cx).text().trim().to_owned();
        let clear_key = editor.clear_api_key;
        let allow_insecure_http = if ai_requires_insecure_http_confirmation(&base_url).is_some() {
            editor.allow_insecure_http
        } else {
            false
        };
        if let Err(err) = shellune_ai::resolve_models_url(protocol, &base_url, allow_insecure_http)
        {
            if let Some(editor) = self.ai_provider_editor.as_mut() {
                editor.models_state = Some(AiModelsFetchState::Failed {
                    message: err.to_string(),
                });
            }
            cx.notify();
            return;
        }

        let existing_has_key = id
            .and_then(|existing| self.ai_providers.get(existing))
            .is_some_and(AiProviderConfig::has_api_key);
        let api_key: Option<SecretString> = if !raw_key.is_empty() {
            Some(SecretString::new(raw_key))
        } else if clear_key {
            None
        } else if let Some(existing_id) = id.filter(|_| existing_has_key) {
            match self.ai_api_key(existing_id) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked) => {
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.models_state = Some(AiModelsFetchState::VaultLocked);
                    }
                    self.security_begin(Vec::new(), cx);
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(super::security::SecurityPending::AiSecrets, cx);
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.models_state = Some(AiModelsFetchState::VaultLocked);
                    }
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.models_state = Some(AiModelsFetchState::Failed { message: reason });
                    }
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };

        let fetch_id = self.next_ai_provider_test_id;
        self.next_ai_provider_test_id = self.next_ai_provider_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.models_state = Some(AiModelsFetchState::Running {
                request_id: fetch_id,
                cancel: Arc::clone(&cancel),
            });
        }

        let (tx, rx) = oneshot::channel();
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let client = AiClient::new();
            let result = client.list_models(
                protocol,
                &base_url,
                allow_insecure_http,
                api_key.as_ref(),
                &worker_cancel,
            );
            let _ = tx.send(result);
        });

        cx.spawn(async move |view, cx| {
            if let Ok(result) = rx.await {
                let _ = view.update(cx, |this, cx| {
                    this.finish_ai_provider_models_fetch(editor_gen, fetch_id, result, cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn finish_ai_provider_models_fetch(
        &mut self,
        editor_gen: u64,
        fetch_id: u64,
        result: Result<Vec<String>, AiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        if editor.generation != editor_gen {
            return;
        }
        let still_active = matches!(
            editor.models_state,
            Some(AiModelsFetchState::Running { request_id, .. }) if request_id == fetch_id
        );
        if !still_active {
            return;
        }
        match result {
            Ok(models) => {
                editor.models_state = Some(AiModelsFetchState::Loaded { models });
            }
            Err(AiError::Cancelled) => {
                editor.models_state = None;
            }
            Err(err) => {
                editor.models_state = Some(AiModelsFetchState::Failed {
                    message: err.to_string(),
                });
            }
        }
        cx.notify();
    }

    /// Runs a secret-safe connection probe for the current provider editor values
    /// backed by `AiClient::test_connection` (R5, R9).
    pub fn test_ai_provider_connection(&mut self, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() {
            return;
        }
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.cancel_test();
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
        let editor_gen = editor.generation;
        let id = editor.id;
        let raw_name = editor.name.read(cx).text().trim().to_owned();
        let probe_name = if raw_name.is_empty() {
            "Connection test".to_owned()
        } else {
            raw_name
        };
        let protocol = editor.protocol;
        let base_url = editor.base_url.read(cx).text().to_owned();
        let model = editor.model.read(cx).text().to_owned();
        let raw_key = editor.api_key.read(cx).text().trim().to_owned();
        let clear_key = editor.clear_api_key;
        let allow_insecure_http = if ai_requires_insecure_http_confirmation(&base_url).is_some() {
            editor.allow_insecure_http
        } else {
            false
        };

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

        let probe_config = match AiProviderConfig::new(
            probe_name,
            protocol,
            base_url,
            model,
            allow_insecure_http,
            has_api_key,
        ) {
            Ok(config) => config,
            Err(problem) => {
                self.report_ai_provider_field_problem(problem, cx);
                return;
            }
        };

        // Resolve API key: typed key takes precedence; existing stored key respects Vault lock.
        let api_key: Option<SecretString> = if !raw_key.is_empty() {
            Some(SecretString::new(raw_key))
        } else if clear_key {
            None
        } else if let Some(existing_id) = id.filter(|_| existing_has_key) {
            match self.ai_api_key(existing_id) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked) => {
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.test_state = Some(AiConnectionTestState::VaultLocked);
                    }
                    self.security_begin(Vec::new(), cx);
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(super::security::SecurityPending::AiSecrets, cx);
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.test_state = Some(AiConnectionTestState::VaultLocked);
                    }
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    if let Some(editor) = self.ai_provider_editor.as_mut() {
                        editor.test_state = Some(AiConnectionTestState::Failed { message: reason });
                    }
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };

        let test_id = self.next_ai_provider_test_id;
        self.next_ai_provider_test_id = self.next_ai_provider_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.test_state = Some(AiConnectionTestState::Running {
                request_id: test_id,
                cancel: Arc::clone(&cancel),
            });
        }

        let (tx, rx) = oneshot::channel();
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let client = AiClient::new();
            let result = client.test_connection(&probe_config, api_key.as_ref(), &worker_cancel);
            let _ = tx.send(result);
        });

        cx.spawn(async move |view, cx| {
            if let Ok(result) = rx.await {
                let _ = view.update(cx, |this, cx| {
                    this.finish_ai_provider_connection_test(editor_gen, test_id, result, cx);
                });
            }
        })
        .detach();

        cx.notify();
    }

    /// Cancels any in-flight AI provider connection probe (R5).
    pub fn cancel_ai_provider_connection_test(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.cancel_test();
            cx.notify();
        }
    }

    fn finish_ai_provider_connection_test(
        &mut self,
        editor_gen: u64,
        test_id: u64,
        result: Result<u64, AiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        if editor.generation != editor_gen {
            return;
        }
        let still_matching = matches!(
            editor.test_state,
            Some(AiConnectionTestState::Running { request_id, .. }) if request_id == test_id
        );
        if !still_matching {
            return;
        }
        editor.test_state = match result {
            Ok(elapsed_ms) => Some(AiConnectionTestState::Succeeded { elapsed_ms }),
            Err(AiError::Cancelled) => None,
            Err(error) => Some(AiConnectionTestState::Failed {
                message: error.to_string(),
            }),
        };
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
                        this.ai_panel.pending_clear_all = true;
                        cx.notify();
                    })),
            );
        }
        if self.ai_panel.pending_clear_all && !self.ai_history.is_empty() {
            card = card.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.clear_history.confirm_bar".to_owned())
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.clear_all_history_prompt),
                    )
                    .child(
                        components::compact_button(
                            strings.clear_all_history_confirm,
                            Variant::Danger,
                            metrics,
                        )
                        .flex_none()
                        .id("settings.ai.clear_history.confirm")
                        .debug_selector(|| "settings.ai.clear_history.confirm".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.ai_clear_all_history(cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(strings.cancel, Variant::Ghost, metrics)
                            .flex_none()
                            .id("settings.ai.clear_history.cancel")
                            .debug_selector(|| "settings.ai.clear_history.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.ai_panel.pending_clear_all = false;
                                cx.notify();
                            })),
                    ),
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

        let test_running = matches!(
            editor.test_state,
            Some(AiConnectionTestState::Running { .. })
        );

        let mut preset_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.ai.presets".to_owned());
        for preset in AiProviderPreset::ALL {
            let selector = preset.selector();
            preset_row = preset_row.child(
                components::compact_button(
                    ai_preset_label(preset, self.workspace.locale()),
                    if editor.preset == preset {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_provider_apply_preset(preset, cx);
                    }))
                }),
            );
        }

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
                        this.ai_provider_select_protocol(AiProtocol::OpenAiCompatible, cx);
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
                        this.ai_provider_select_protocol(AiProtocol::OpenAiResponses, cx);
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
                        this.ai_provider_select_protocol(AiProtocol::Anthropic, cx);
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

        let fetching_models = matches!(
            editor.models_state,
            Some(AiModelsFetchState::Running { .. })
        );
        let model_row = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .child(div().flex_1().min_w_0().child(model_control))
            .when(!save_pending, |row| {
                row.child(
                    components::compact_button_with_state(
                        if fetching_models {
                            strings.fetching_models
                        } else {
                            strings.fetch_models
                        },
                        Variant::Secondary,
                        if fetching_models {
                            ControlState::Disabled
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .flex_none()
                    .id("settings.ai.editor.fetch_models")
                    .debug_selector(|| "settings.ai.editor.fetch_models".to_owned())
                    .when(!fetching_models, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            this.fetch_ai_provider_models(cx);
                        }))
                    }),
                )
            });

        let fetched_models_block: Option<Div> = match editor.models_state.as_ref() {
            Some(AiModelsFetchState::Loaded { models }) if !models.is_empty() => {
                let query = editor.model.read(cx).text().trim().to_ascii_lowercase();
                let filtered: Vec<&String> = models
                    .iter()
                    .filter(|m| query.is_empty() || m.to_ascii_lowercase().contains(&query))
                    .take(24)
                    .collect();
                let list = if filtered.is_empty() {
                    models.iter().take(24).collect()
                } else {
                    filtered
                };
                let count_label = copy::fill(
                    strings.models_fetched_count,
                    &[("count", &models.len().to_string())],
                );
                let mut chips = div()
                    .flex()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE));
                for (midx, model_id) in list.into_iter().enumerate() {
                    let chosen = model_id.clone();
                    let label = model_id.clone();
                    chips = chips.child(
                        components::compact_button(label, Variant::Ghost, metrics)
                            .id(("settings.ai.model.pick", midx))
                            .debug_selector(move || format!("settings.ai.model.pick.{midx}"))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                if let Some(editor) = this.ai_provider_editor.as_ref() {
                                    let field = editor.model.clone();
                                    field.update(cx, |f, cx| f.set_text(&chosen, cx));
                                }
                                cx.notify();
                            })),
                    );
                }
                Some(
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
                        .bg(theme::swatch(palette::RAISED))
                        .debug_selector(|| "settings.ai.models.list".to_owned())
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(count_label)),
                        )
                        .child(chips),
                )
            }
            Some(AiModelsFetchState::Loaded { .. }) => Some(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.models_empty),
            ),
            Some(AiModelsFetchState::Failed { message }) => Some(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.models.err".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(message.clone())),
                    ),
            ),
            Some(AiModelsFetchState::VaultLocked) => Some(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "settings.ai.models.locked".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.vault_locked_body),
                    ),
            ),
            _ => None,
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
            .child(components::field_row(strings.field_preset, metrics).child(preset_row))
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
            .child(components::field_row(strings.field_model, metrics).child(model_row))
            .children(fetched_models_block)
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

        match editor.test_state.as_ref() {
            Some(AiConnectionTestState::Succeeded { elapsed_ms }) => {
                let ms = elapsed_ms.to_string();
                let label = copy::fill(strings.test_connection_ok, &[("ms", &ms)]);
                form = form.child(
                    components::banner(Tone::Positive, metrics)
                        .debug_selector(|| "settings.ai.editor.test.ok".to_owned())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(label)),
                        ),
                );
            }
            Some(AiConnectionTestState::Failed { message }) => {
                form = form.child(
                    components::banner(Tone::Danger, metrics)
                        .debug_selector(|| "settings.ai.editor.test.err".to_owned())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(message.clone())),
                        ),
                );
            }
            Some(AiConnectionTestState::VaultLocked) => {
                form = form.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "settings.ai.editor.test.vault_locked".to_owned())
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(strings.vault_locked_body),
                        )
                        .child(
                            components::compact_button(
                                strings.unlock_vault,
                                Variant::Primary,
                                metrics,
                            )
                            .flex_none()
                            .id("settings.ai.editor.test.unlock")
                            .debug_selector(|| "settings.ai.editor.test.unlock".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.security_begin(Vec::new(), cx);
                                },
                            )),
                        ),
                );
            }
            Some(AiConnectionTestState::Running { .. }) | None => {}
        }

        form.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .child(if test_running {
                            components::compact_button(
                                strings.cancel_test,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("settings.ai.editor.test.cancel")
                            .debug_selector(|| "settings.ai.editor.test.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cancel_ai_provider_connection_test(cx);
                            }))
                            .into_any_element()
                        } else {
                            components::compact_button_with_state(
                                strings.test_connection,
                                Variant::Secondary,
                                if save_pending {
                                    ControlState::Disabled
                                } else {
                                    ControlState::Resting
                                },
                                metrics,
                            )
                            .id("settings.ai.editor.test")
                            .debug_selector(|| "settings.ai.editor.test".to_owned())
                            .when(!save_pending, |button| {
                                button.on_click(cx.listener(|this, _event, window, cx| {
                                    this.remember_ai_provider_editor_focus(window, cx);
                                    this.test_ai_provider_connection(cx);
                                }))
                            })
                            .into_any_element()
                        })
                        .when(test_running, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(metrics.scale(spacing::HALF))
                                    .debug_selector(|| "settings.ai.editor.test.running".to_owned())
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(components::loading_indicator(metrics))
                                    .child(strings.testing_connection),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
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
                                    if this.request_ai_provider_editor_leave(
                                        AiProviderLeaveIntent::Cancel,
                                        cx,
                                    ) {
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
                ),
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
                let scope = self.ai_scope_key();
                let mut stream = AiStreamState::new(
                    0,
                    Arc::new(AtomicBool::new(false)),
                    conversation,
                    scope,
                    self.active,
                    provider_id,
                );
                stream.partial = "Static fixture text standing for a reply that is still \
                              arriving: compare the upstream timeout with the gateway's \
                              before changing the retry policy, then"
                    .to_owned();
                self.ai_panel.stream = Some(stream);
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

    /// Whether the actions under message `idx` show without the pointer, for tests.
    #[cfg(test)]
    pub(crate) fn ai_reply_actions_pinned_for_test(&self, idx: usize) -> bool {
        let last = self.ai_reply_indices().last().copied();
        self.ai_reply_actions_pinned(idx, last, self.ai_keyboard_reply())
    }

    /// The reply the keyboard is on while the transcript has the keys, for tests.
    #[cfg(test)]
    pub(crate) fn ai_keyboard_reply_for_test(&self) -> Option<usize> {
        self.ai_keyboard_reply()
    }

    /// Why Send cannot send now, or `None`, for tests.
    #[cfg(test)]
    pub(crate) fn ai_send_blocked_for_test(&self, cx: &App) -> Option<&'static str> {
        let conversation = self.ai_conversation_id();
        let has_text = self
            .ai_panel
            .prompt
            .as_ref()
            .is_some_and(|area| !area.read(cx).text().trim().is_empty());
        self.ai_send_blocked(&conversation, self.active_ai_provider().is_some(), has_text)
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
            AiHistoryMessage::new(role, content, now_unix()),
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

    #[cfg(test)]
    pub(crate) fn ai_send_on_enter_for_test(&self) -> bool {
        self.ai_send_on_enter
    }

    #[cfg(test)]
    pub(crate) fn ai_threads_for_current_scope_for_test(&self) -> Vec<(String, Option<String>)> {
        let scope = self.ai_scope_key();
        self.ai_history
            .threads_for_scope(&scope)
            .into_iter()
            .map(|conv| (conv.id.clone(), conv.display_title()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn ai_preview_chip_for_test(&self) -> Option<usize> {
        self.ai_panel.preview_chip
    }

    #[cfg(test)]
    pub(crate) fn ai_pending_clear_all_for_test(&self) -> bool {
        self.ai_panel.pending_clear_all
    }

    #[cfg(test)]
    pub(crate) fn ai_can_jump_to_streaming_for_test(&self) -> bool {
        self.ai_streaming_jump_target().is_some()
    }

    #[cfg(test)]
    pub(crate) fn ai_set_start_error_for_test(
        &mut self,
        conv_id: &str,
        error: &str,
        cx: &mut Context<Self>,
    ) {
        self.ai_panel.set_start_error(conv_id, error);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_start_error_for_test(&self) -> Option<String> {
        self.ai_panel.error.clone()
    }

    #[cfg(test)]
    pub(crate) fn ai_close_session_for_test(
        &mut self,
        id: shellune_core::SessionId,
        cx: &mut Context<Self>,
    ) {
        self.close_session(id, cx);
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_test_state_for_test(&self) -> Option<String> {
        self.ai_provider_editor
            .as_ref()
            .and_then(|editor| editor.test_state.as_ref())
            .map(|state| match state {
                AiConnectionTestState::Running { .. } => "running".to_owned(),
                AiConnectionTestState::Succeeded { elapsed_ms } => format!("ok:{elapsed_ms}"),
                AiConnectionTestState::Failed { message } => format!("err:{message}"),
                AiConnectionTestState::VaultLocked => "vault_locked".to_owned(),
            })
    }

    #[cfg(test)]
    pub(crate) fn ai_provider_focused_field_for_test(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<&'static str> {
        let editor = self.ai_provider_editor.as_ref()?;
        if editor.name.read(cx).focus_handle().is_focused(window) {
            Some("name")
        } else if editor.base_url.read(cx).focus_handle().is_focused(window) {
            Some("base_url")
        } else if editor.model.read(cx).focus_handle().is_focused(window) {
            Some("model")
        } else if editor.api_key.read(cx).focus_handle().is_focused(window) {
            Some("api_key")
        } else {
            None
        }
    }
}

/// Converts up to `MAX_HISTORY_TURNS_SENT` messages from `conv` (optionally
/// stopping before `stop_before`) into wire [`ChatMessage`] turns, replaying
/// in-memory attached context chips on prior user turns so multi-turn follow-ups
/// retain previously attached terminal output, command blocks, or notes.
fn build_chat_history(
    conv: Option<&shellune_storage::AiConversation>,
    stop_before: Option<usize>,
    turn_contexts: &std::collections::HashMap<(String, usize), ExplicitContext>,
) -> Vec<ChatMessage> {
    let Some(conv) = conv else {
        return Vec::new();
    };
    let end = stop_before
        .unwrap_or(conv.messages.len())
        .min(conv.messages.len());
    let start = end.saturating_sub(MAX_HISTORY_TURNS_SENT);
    conv.messages[start..end]
        .iter()
        .enumerate()
        .map(|(offset, msg)| {
            let msg_idx = start + offset;
            match msg.role {
                AiMessageRole::User => {
                    let wire = turn_contexts
                        .get(&(conv.id.clone(), msg_idx))
                        .filter(|ctx| !ctx.is_empty())
                        .map(|ctx| assemble_user_prompt(&msg.content, ctx))
                        .unwrap_or_else(|| msg.content.clone());
                    ChatMessage::user(wire)
                }
                AiMessageRole::Assistant => ChatMessage::assistant(msg.content.clone()),
            }
        })
        .collect()
}

fn ai_preset_label(preset: AiProviderPreset, locale: copy::Locale) -> &'static str {
    let strings = copy::ai_for(locale);
    match preset {
        AiProviderPreset::OpenAi => strings.preset_openai,
        AiProviderPreset::Anthropic => strings.preset_anthropic,
        AiProviderPreset::DeepSeek => strings.preset_deepseek,
        AiProviderPreset::OpenRouter => strings.preset_openrouter,
        AiProviderPreset::Gemini => strings.preset_gemini,
        AiProviderPreset::Ollama => strings.preset_ollama,
        AiProviderPreset::Custom => strings.preset_custom,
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
        .flex_none()
        .w_full()
        .min_w_0()
        .when(is_assistant, |row| row.justify_start())
        .when(!is_assistant, |row| row.justify_end())
}

/// A message in the transcript: a reply takes the whole width on the panel's own
/// canvas with no card of its own, so its Markdown and code blocks get every pixel;
/// the user's own words keep a definite-width tinted bubble on the right so Taffy
/// measures wrapped text at its real width instead of inflating its height.
fn ai_bubble(is_assistant: bool, metrics: Metrics) -> Div {
    let bubble = div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE));
    if is_assistant {
        bubble.w_full().py(metrics.scale(spacing::HALF))
    } else {
        bubble
            .w(relative(AI_BUBBLE_SHARE))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::ACCENT_TINT))
    }
}

/// Picks a readable default note title from an AI Markdown reply:
/// prefers the first Markdown heading, then the first non-fence prose line,
/// then the first non-comment command inside a code block, never a fence marker
/// such as `` ```sh ``.
fn ai_suggested_note_title(content: &str) -> String {
    const MAX_CHARS: usize = 60;
    let mut in_fence = false;
    let mut first_heading: Option<String> = None;
    let mut first_prose: Option<String> = None;
    let mut first_code: Option<String> = None;

    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if in_fence {
            if first_code.is_none() && !trimmed.starts_with('#') {
                first_code = Some(trimmed.to_owned());
            }
            continue;
        }
        if trimmed
            .chars()
            .all(|ch| matches!(ch, '-' | '*' | '_' | ' '))
        {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let clean = rest.trim_start_matches('#').trim();
            if !clean.is_empty() && first_heading.is_none() {
                first_heading = Some(clean.to_owned());
                break;
            }
            continue;
        }
        if first_prose.is_none() {
            let clean = trimmed
                .trim_start_matches(['>', '-', '*', '+'])
                .trim()
                .trim_matches('`')
                .trim();
            if !clean.is_empty() {
                first_prose = Some(clean.to_owned());
            }
        }
    }

    let picked = first_heading
        .or(first_prose)
        .or(first_code)
        .unwrap_or_else(|| "AI Note".to_owned());
    let mut chars = picked.chars();
    let head: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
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

#[cfg(test)]
mod note_title_tests {
    use super::ai_suggested_note_title;

    #[test]
    fn skips_code_fences_and_picks_prose_or_heading_or_command() {
        let fenced_first =
            "```sh\nsudo find /var -type f\n```\n\n递归列出 /var 下最大的 10 个普通文件。";
        assert_eq!(
            ai_suggested_note_title(fenced_first),
            "递归列出 /var 下最大的 10 个普通文件。"
        );

        let with_heading = "```sh\necho hi\n```\n## Disk Usage\nDetails here";
        assert_eq!(ai_suggested_note_title(with_heading), "Disk Usage");

        let code_only = "```bash\n# comment\nsystemctl restart nginx\n```";
        assert_eq!(
            ai_suggested_note_title(code_only),
            "systemctl restart nginx"
        );
    }
}
