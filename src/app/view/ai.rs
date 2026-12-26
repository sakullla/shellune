//! Built-in AI Assistant UI and Settings AI Provider management (R1–R7, R9, R11).
//!
//! Deliberately contains zero ACP (Agent Client Protocol) UI or configuration (R11).
//! Never reads terminal scrollback implicitly: only user-attached chips in
//! [`shellune_ai::ExplicitContext`] are ever sent to a model provider (R6).

mod activity;
mod attach_menu;
mod attachments;
pub(super) use attach_menu::AttachCatalog;
mod context;
pub(super) use attachments::AI_FILE_ATTACH_MAX_BYTES;
#[cfg(feature = "ui-capture")]
mod capture;
mod external;
#[cfg(any(test, feature = "ui-capture"))]
mod fixtures;
mod history;
mod history_question;
mod inspector;
mod mentions;
mod monitor_sources;
mod provider_editor;
mod provider_models;
mod review;
mod suggestions;
mod welcome;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, KeyDownEvent, MouseButton, ScrollWheelEvent,
    SharedString, Stateful, Window, div, px, relative,
};

use shellune_ai::{
    AiClient, AiError, AiToolCall, AiToolSpec, ChatMessage, ChatRequest, CommandBlockContext,
    ContextChip, DEFAULT_SYSTEM_PROMPT, ExplicitContext, FileContextSource, HostMetadataContext,
    InlineCommandContext, MAX_CONTEXT_CHIP_CHARS, MonitorContext, MonitorContextKind, NoteContext,
    SnippetContext, StreamEvent, StreamResponse, assemble_user_prompt,
    inline_command_system_prompt, parse_inline_command_response,
};
use shellune_core::tool_policy::{
    Capability, DenyReason, ExternalMcpDecision, PolicyDecision, is_external_mcp_tool,
};
use shellune_core::{
    AiProtocol, AiProviderConfig, AiProviderId, AiReasoningEffort,
    DEFAULT_AI_CONTEXT_WINDOW_TOKENS, ExternalMcpServerId, FileKind, GroupPath, HostId, MdBlock,
    NoteId, NoteScope, SecretString, SessionId, SessionKind, SnippetId,
    ai_requires_insecure_http_confirmation, join_path,
};
use shellune_mcp::{
    ApprovalContext, ApprovalOperation, ApprovalRiskAssessment, ApprovalRiskLevel, CreateNoteInput,
    DEFAULT_COMMAND_BLOCKS_LIMIT, DEFAULT_LIST_SNIPPETS_LIMIT, DEFAULT_MONITOR_PROCESSES_LIMIT,
    DEFAULT_MONITOR_RUNTIME_LIMIT, DEFAULT_READ_MAX_BYTES, DEFAULT_READ_MAX_LINES,
    DEFAULT_SEARCH_NOTES_LIMIT, DEFAULT_SFTP_LIST_LIMIT, DEFAULT_SFTP_READ_MAX_BYTES,
    ExecuteCommandOptions, McpAuditEvent, McpAuditOutcome, McpMonitorProcessSort,
    McpMonitorRuntimeQuery, SearchNotesQuery, SftpWritePreview, UpdateNoteInput,
    assess_approval_risk_with_context, redact_sensitive_text_with_secret, tool_catalog_for,
};
use shellune_storage::{
    AiExecutionPlan, AiHistoryMessage, AiMessageRole, AiPlanStepStatus, AiStoredToolRecord,
    AiStoredUsage,
};
use shellune_terminal::{BlockStatus, CommandBlockId};

use super::ShelluneView;
use super::notes::AI_MODAL_WIDTH;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::ai::ai_read_approval_risk;
use crate::app::ai::{
    AI_AUTO_COMPACT_TRIGGER_PCT, AI_MAX_TOOL_STEPS, AiComposerDraft, AiConnectionTestState,
    AiContextBudget, AiFailureKind, AiHistoryAction, AiHistoryQuestion, AiInspector,
    AiInspectorKind, AiLastRequest, AiModelsFetchState, AiMultiFileApprovalBatch,
    AiMultiFileApprovalItem, AiPendingOperation, AiPendingToolApproval, AiProviderEditor,
    AiProviderOriginal, AiProviderPreset, AiProviderSaveError, AiScopeFilter, AiStreamState,
    AiSurfaceMode, AiVaultKeyError, OPENAI_DEFAULT_BASE_URL, ai_approval_requires_explicit_gate,
    ai_context_budget_estimate, ai_error_looks_like_unsupported_tools, ai_tool_is_read_only,
    compact_wire_messages_for_window, default_base_url_for_protocol, estimate_tokens,
    estimate_wire_context_tokens, format_compact_tokens, format_conversation_markdown,
    is_protocol_default_base_url, new_draft_thread_id, parse_ai_mention_token,
    parse_optional_output_limit, strip_ai_mention_token,
};
use crate::app::components::{self, ButtonSize, ControlState, Variant};
use crate::app::copy;
use crate::app::files::FileSource;
use crate::app::icons::{self, Icon};
use crate::app::layout::Node;
use crate::app::markdown::{
    CodeAction, MarkdownOptions, count_markdown_find_matches, find_matches_in_text,
    parse_markdown_cached, render_markdown, selectable_plain_text,
};
use crate::app::nav::Destination;
use crate::app::notes::now_unix;
use crate::app::terminal::TerminalPane;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Elevated as _, Elevation, Metrics, Tone, palette, radius, spacing};

/// Maximum height of the AI prompt input box before scrolling, before zoom.
const AI_PROMPT_MAX_HEIGHT: f32 = 120.0;

/// Maximum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MAX_HEIGHT: f32 = 360.0;
const AI_EMPTY_PROMPTS_MAX_WIDTH: f32 = 340.0;
const AI_EMPTY_PROMPTS_FULL_WIDTH: f32 = 560.0;
const AI_COMPOSER_MIN_HEIGHT: f32 = 48.0;
const AI_COMPOSER_FULL_MIN_HEIGHT: f32 = 56.0;
/// Docked panel width, before text scale, under which the composer's bottom row is
/// drawn compact so Send stays in view (R4).
pub(crate) const AI_COMPOSER_COMPACT_WIDTH: f32 = 340.0;
const AI_THINKING_MAX_HEIGHT: f32 = 140.0;
const AI_SIDEBAR_WIDTH: f32 = 252.0;
const AI_SIDEBAR_BREAKPOINT: f32 = 760.0;
const AI_FULLSCREEN_CONTENT_MAX_WIDTH: f32 = 760.0;
/// Border drawn by the composer and the user message, independent of zoom.
const AI_FRAME_BORDER: f32 = components::HAIRLINE_WIDTH;
/// Allow for subpixel rounding when aligning the measured text with its bubble.
const AI_TEXT_ROUNDING: f32 = 2.0;
const AI_MODEL_ROWS: usize = 6;
const AI_MODEL_ROW_HEIGHT: f32 = 30.0;
const AI_PROVIDER_DIALOG_WIDTH: f32 = 660.0;
const AI_RULE_AREA_MAX_HEIGHT: f32 = 120.0;
const AI_APPROVAL_PAYLOAD_MAX_HEIGHT: f32 = 140.0;
const AI_TOOL_SUMMARY_MAX_HEIGHT: f32 = 120.0;
const AI_OPTION_FIELD_WIDTH: f32 = 210.0;
const AI_FIND_BAR_MAX_WIDTH: f32 = 240.0;
const AI_STREAM_DOT_SIZE: f32 = 8.0;

/// Minimum height of the AI transcript in modal form, before zoom.
const AI_MODAL_CHAT_MIN_HEIGHT: f32 = 128.0;

/// What the AI dialog draws around its transcript, before zoom: the window margin,
/// the dialog's header, the thread bar, the toolbar, the composer with its hint and
/// the padding. The transcript gets what the window leaves, so the composer stays
/// inside a small window.
const AI_MODAL_CHAT_CHROME: f32 = 294.0;

/// How many recent command blocks the attach menu offers.
const AI_ATTACH_BLOCKS: usize = 20;

/// How far from its top the transcript may sit and still count as at its top: layout
/// rounding, not a scroll.
const AI_SCROLL_ROUNDING: f32 = 0.5;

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

/// Keep the exact approved session generation through each asynchronous write.
struct ApprovedFile {
    call: AiToolCall,
    operation: ApprovalOperation,
    input_summary: Option<String>,
    session_tag: Option<shellune_core::EventTag>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovalScope {
    Once,
    Chat,
    Always,
}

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
#[derive(Clone, Debug, PartialEq, Eq)]
enum AiSlashKind {
    /// Replaces composer text with a localized or custom prompt template.
    Prompt(String),
    /// Immediately attaches the active terminal's recent output lines.
    AttachRecentOutput,
    /// Summarizes earlier turns and compacts the current conversation context.
    CompactChat,
    /// Starts a new conversation thread in the current scope.
    NewChat,
    /// Prompts to clear the current conversation.
    ClearChat,
}

/// Maximum file entries listed in one `@file` mention query.
const AI_MENTION_FILE_LIMIT: usize = 16;
/// Maximum number of candidates in the context menu.
const AI_MENTION_MAX_ITEMS: usize = 36;

/// Category grouping inside the `@` multi-context mention popover (R5, R7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiMentionCategory {
    Session,
    CommandBlock,
    Note,
    Host,
    File,
    Monitor,
    Snippet,
}

impl AiMentionCategory {
    fn heading(self, locale: copy::Locale) -> &'static str {
        let strings = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        match self {
            Self::Session => strings.mention_group_sessions,
            Self::CommandBlock => strings.mention_group_blocks,
            Self::Note => strings.mention_group_notes,
            Self::Host => strings.mention_group_hosts,
            Self::File => wb.ai_mention_file,
            Self::Monitor => wb.ai_mention_monitor,
            Self::Snippet => wb.ai_mention_snippet,
        }
    }
}

/// Target backing one `@file` mention or `+ Attach` file item (R5).
#[derive(Clone, Debug, PartialEq, Eq)]
enum AiMentionFileTarget {
    Local {
        path: PathBuf,
        session_label: Option<String>,
    },
    Sftp {
        session_id: SessionId,
        remote_path: String,
    },
}

/// What selecting one `@` mention item attaches as a standard desensitized context chip (R5, R7).
#[derive(Clone, Debug, PartialEq, Eq)]
enum AiMentionKind {
    SessionOutput(SessionId),
    CommandBlock(CommandBlockId),
    Note(NoteId),
    HostMetadata(HostId),
    File(AiMentionFileTarget),
    Monitor {
        session_id: SessionId,
        scope: MonitorContextKind,
    },
    OpenMonitor,
    Snippet(SnippetId),
}

/// One searchable entry offered by the AI composer `@` mention popover (R7).
#[derive(Clone, Debug)]
struct AiMentionItem {
    selector: String,
    category: AiMentionCategory,
    icon: Icon,
    title: String,
    badge: Option<(String, Tone)>,
    detail: Option<String>,
    search_haystack: String,
    kind: AiMentionKind,
}

/// Maps `target_idx` in `items` to its direct child index inside `ai.mention_menu.list`,
/// accounting for the `AiMentionCategory` header divs inserted before each category group.
fn ai_mention_child_index(items: &[AiMentionItem], target_idx: usize) -> usize {
    let mut child_idx = 0usize;
    let mut last_cat: Option<AiMentionCategory> = None;
    for (idx, item) in items.iter().enumerate() {
        if last_cat != Some(item.category) {
            last_cat = Some(item.category);
            child_idx += 1;
        }
        if idx == target_idx {
            return child_idx;
        }
        child_idx += 1;
    }
    child_idx
}

fn collect_mention_session_ids(node: &Node, out: &mut Vec<SessionId>) {
    match node {
        Node::Leaf(leaf) => {
            if let Some(session_id) = leaf.session()
                && !out.contains(&session_id)
            {
                out.push(session_id);
            }
        }
        Node::Split { first, second, .. } => {
            collect_mention_session_ids(first, out);
            collect_mention_session_ids(second, out);
        }
    }
}

/// One `/` slash command entry offered in the AI composer (built-in or user custom, R2, R4).
#[derive(Clone, Debug, PartialEq, Eq)]
struct AiSlashCommand {
    name: String,
    desc: String,
    kind: AiSlashKind,
}

fn ai_builtin_slash_commands(locale: copy::Locale) -> Vec<AiSlashCommand> {
    let strings = copy::ai_for(locale);
    let wb = copy::workbench_ux::workbench_ux_for(locale);
    vec![
        AiSlashCommand {
            name: "explain".to_owned(),
            desc: strings.slash_explain_desc.to_owned(),
            kind: AiSlashKind::Prompt(strings.slash_explain_prompt.to_owned()),
        },
        AiSlashCommand {
            name: "command".to_owned(),
            desc: strings.slash_command_desc.to_owned(),
            kind: AiSlashKind::Prompt(strings.slash_command_prompt.to_owned()),
        },
        AiSlashCommand {
            name: "troubleshoot".to_owned(),
            desc: strings.slash_troubleshoot_desc.to_owned(),
            kind: AiSlashKind::Prompt(strings.slash_troubleshoot_prompt.to_owned()),
        },
        AiSlashCommand {
            name: "runbook".to_owned(),
            desc: strings.slash_runbook_desc.to_owned(),
            kind: AiSlashKind::Prompt(strings.slash_runbook_prompt.to_owned()),
        },
        AiSlashCommand {
            name: "summarize".to_owned(),
            desc: strings.slash_summarize_desc.to_owned(),
            kind: AiSlashKind::Prompt(strings.slash_summarize_prompt.to_owned()),
        },
        AiSlashCommand {
            name: "attach".to_owned(),
            desc: strings.slash_attach_desc.to_owned(),
            kind: AiSlashKind::AttachRecentOutput,
        },
        AiSlashCommand {
            name: "compact".to_owned(),
            desc: wb.ai_slash_compact_desc.to_owned(),
            kind: AiSlashKind::CompactChat,
        },
        AiSlashCommand {
            name: "new".to_owned(),
            desc: strings.slash_new_desc.to_owned(),
            kind: AiSlashKind::NewChat,
        },
        AiSlashCommand {
            name: "clear".to_owned(),
            desc: strings.slash_clear_desc.to_owned(),
            kind: AiSlashKind::ClearChat,
        },
    ]
}

fn reveal_settings_row(scroll: &gpui::ScrollHandle, row: gpui::Bounds<gpui::Pixels>) {
    let clip = scroll.bounds();
    let dy = if row.top() < clip.top() {
        clip.top() - row.top()
    } else {
        (clip.bottom() - row.bottom()).min(px(0.0))
    };
    let offset = scroll.offset();
    scroll.set_offset(gpui::point(offset.x, offset.y + dy));
}

pub(super) struct ModelCatalog {
    items: Rc<Vec<PickerItem>>,
    targets: Rc<Vec<(AiProviderId, String)>>,
}

/// Resolved `(provider, model)` binding for one conversation plus any gentle
/// fallback notice when a previously bound provider or model was removed (R2).
#[derive(Clone, Debug)]
struct AiResolvedModel<'a> {
    provider: &'a AiProviderConfig,
    model: String,
    fallback_notice: Option<String>,
}

impl ShelluneView {
    // Duplicate names need the same identity in Settings, search and the composer.
    // Never include paths, query strings or credentials from the provider URL.
    fn ai_provider_label(&self, provider: &AiProviderConfig) -> String {
        let providers = self.ai_providers.providers();
        let duplicate = |p: &AiProviderConfig| {
            p.id() != provider.id() && p.name().eq_ignore_ascii_case(provider.name())
        };
        if !providers.iter().any(duplicate) {
            return provider.name().to_owned();
        }
        let id = provider.id().to_string();
        let short = &id[..8];
        let code = if providers
            .iter()
            .filter(|p| duplicate(p))
            .any(|p| p.id().to_string().starts_with(short))
        {
            &id
        } else {
            short
        };
        let host = provider
            .base_url()
            .split_once("://")
            .and_then(|(_, tail)| tail.split(['/', '?', '#']).next())
            .filter(|host| !host.contains('@'))
            .unwrap_or_default();
        format!("#{code} {} · {host}", provider.name())
    }

    fn ai_model_label(&self, resolved: &AiResolvedModel<'_>) -> String {
        format!(
            "{} · {}",
            self.ai_provider_label(resolved.provider),
            resolved.model
        )
    }
}

/// What the Retry of a storage banner over the conversation does again (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AiStorageRetry {
    /// Read `ai_providers.json` again.
    ProvidersRead,
    /// Read `ai_history.json` again.
    HistoryRead,
    /// Save `ai_history.json` again.
    HistoryWrite,
}

/// Action backing each row of the conversation menu beside the thread switcher.
#[derive(Clone, Copy, Debug)]
enum AiMoreAction {
    FindInChat,
    ExportMarkdown,
    ExportAsNote,
    Rename,
    Delete,
    Clear,
    SendOnEnter,
    Settings,
    Inspector(AiInspectorKind),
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

/// Action backing each row of a question's keyboard menu (R7).
#[derive(Clone, Copy, Debug)]
enum AiUserAction {
    Edit,
    Copy,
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
    ToolCallDelta { name: Option<String>, bytes: usize },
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
                AiStreamMsg::ToolCallDelta { name, bytes } => {
                    if let Some(AiStreamMsg::ToolCallDelta {
                        name: tail_name,
                        bytes: tail_bytes,
                    }) = state.items.back_mut()
                    {
                        if name.is_some() {
                            *tail_name = name;
                        }
                        *tail_bytes = tail_bytes.saturating_add(bytes);
                    } else {
                        state
                            .items
                            .push_back(AiStreamMsg::ToolCallDelta { name, bytes });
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
            self.ai_cancel_all_streams(cx);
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
                self.stop_inactive_line_senders(cx);
            }
            if self.right_dock.close(crate::app::workbench::DockTool::Ai)
                || self.session_side_panel == Some(super::SessionSidePanel::Ai)
            {
                self.sync_session_side_panel_from_dock();
            }
            self.drop_ai_pickers();
            self.ai_reset_transient_ui();
        }
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Cleans up any active Assistant tool loops, pending tool approvals, and per-session
    /// non-high-risk tool grants associated with a closed or restarted terminal session (R3, R4).
    pub(super) fn ai_on_session_closed(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        let session_scope = format!("session:{session_id}");
        let host_scope =
            self.workspace
                .session(session_id)
                .and_then(|session| match session.kind() {
                    SessionKind::Remote { host }
                    | SessionKind::Rdp { host }
                    | SessionKind::Vnc { host }
                    | SessionKind::Serial { host }
                    | SessionKind::Telnet { host } => Some(format!("host:{host}")),
                    SessionKind::Local { .. } => None,
                });
        let matches_scope =
            |scope: &str| scope == session_scope || host_scope.as_deref() == Some(scope);
        let affected_convs: Vec<String> = self
            .ai_panel
            .streams
            .iter()
            .filter(|(_, stream)| {
                let bound_to_session = stream.session_id == Some(session_id)
                    || stream.scope == session_scope
                    || (stream.session_id.is_none() && matches_scope(&stream.scope));
                bound_to_session
                    && (stream.assistant_mode
                        || stream.current_approval.is_some()
                        || stream.current_multi_file_approval.is_some()
                        || stream.running_tool.is_some())
            })
            .map(|(conv_id, _)| conv_id.clone())
            .collect();
        for conv_id in &affected_convs {
            self.ai_cancel_stream_for(conv_id, cx);
            self.ai_panel.clear_session_allowed_tools(conv_id);
        }
        let active_session_thread = self.ai_panel.active_threads.get(&session_scope).cloned();
        let active_host_thread = host_scope
            .as_ref()
            .and_then(|hs| self.ai_panel.active_threads.get(hs))
            .cloned();
        let grant_convs: Vec<String> = self
            .ai_panel
            .session_allowed_tools
            .keys()
            .filter(|conv_id| {
                self.ai_history
                    .get(conv_id)
                    .is_some_and(|conv| matches_scope(conv.effective_scope()))
                    || matches_scope(conv_id.as_str())
                    || active_session_thread.as_deref() == Some(conv_id.as_str())
                    || active_host_thread.as_deref() == Some(conv_id.as_str())
            })
            .cloned()
            .collect();
        for conv_id in grant_convs {
            self.ai_panel.clear_session_allowed_tools(&conv_id);
        }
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

    /// Whether terminal context chips are scrubbed of secrets before they are sent
    /// (R5; absent in the preferences means on).
    pub(crate) fn ai_redact_context(&self) -> bool {
        self.linkage.ai_redact_context()
    }

    /// Turns pre-send redaction of terminal context on or off and saves it (R5).
    pub(crate) fn set_ai_redact_context(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.linkage.ai_redact_context() == on {
            return;
        }
        self.linkage.ai_redact_context = Some(on);
        self.persist_preferences();
        cx.notify();
    }

    /// Whether a failed command offers the explain/fix hint (R2; absent means on).
    pub(crate) fn ai_failure_hint_enabled(&self) -> bool {
        self.linkage.ai_failure_hint()
    }

    /// Turns the failed-command hint on or off for every terminal and saves it (R2).
    pub(crate) fn set_ai_failure_hint(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.linkage.ai_failure_hint() == on {
            return;
        }
        self.linkage.ai_failure_hint = Some(on);
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| pane.set_failure_hint_enabled(on, cx));
        }
        self.persist_preferences();
        cx.notify();
    }

    /// Lifts (`true`) or restores (`false`) redaction for one attached chip (R5).
    pub(super) fn ai_set_chip_unredacted(
        &mut self,
        index: usize,
        unredacted: bool,
        cx: &mut Context<Self>,
    ) {
        if self.ai_panel.context.set_unredacted(index, unredacted) {
            cx.notify();
        }
    }

    /// Attaches a failed command block and sends the assistant the question of
    /// `intent` at once, opening the assistant (R2).
    ///
    /// Only the block goes with the question: chips and words waiting in the
    /// composer stay there for the user's own turn. When the turn cannot start - no
    /// provider, a locked vault, a reply still streaming - the block and the question
    /// are left in the composer instead, beside the guidance the panel shows, and
    /// nothing is sent.
    pub fn ai_ask_about_block(
        &mut self,
        block: CommandBlockContext,
        intent: crate::app::terminal::BlockAiIntent,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        self.open_ai_panel(cx);
        let linkage = copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale());
        let prompt = match intent {
            crate::app::terminal::BlockAiIntent::Explain => linkage.failure_explain_prompt,
            crate::app::terminal::BlockAiIntent::Fix => linkage.failure_fix_prompt,
        };
        let conv_id = self.ai_conversation_id();
        if !self.ai_panel.is_streaming_conversation(&conv_id) {
            let scope = self.ai_scope_for_conversation(&conv_id);
            let context =
                ExplicitContext::new().with_chip(ContextChip::CommandBlock(block.clone()));
            if self
                .ai_dispatch(
                    conv_id,
                    scope,
                    prompt.to_owned(),
                    context,
                    AiDispatchMode::NewTurn,
                    cx,
                )
                .is_ok()
            {
                cx.notify();
                return;
            }
        }
        self.ai_attach_command_block(block, cx);
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.clone()
            && area.read(cx).text().trim().is_empty()
        {
            area.update(cx, |area, cx| area.replace_all(prompt, cx));
        }
        cx.notify();
    }

    /// Answers a terminal's inline command card with one request outside any
    /// conversation (R3).
    ///
    /// The model and key are resolved the way the assistant resolves them, but nothing
    /// is written to the conversation history and no stream state is taken: the
    /// answer goes back to `pane` alone, under `request`. The model is told the
    /// session's shell, operating system, working directory and - for a saved host -
    /// its desensitized metadata. The risk shown is the higher of the model's verdict
    /// and the local scanner's.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ai_inline_command(
        &mut self,
        session: SessionId,
        pane: Entity<crate::app::terminal::TerminalPane>,
        request: u64,
        prompt: String,
        include_recent_output: bool,
        cancel: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        use crate::app::terminal::inline_ai::{
            InlineAiFailure, InlineAiSuggestion, inline_command_risk,
        };
        let deliver = |outcome: Result<InlineAiSuggestion, InlineAiFailure>, cx: &mut App| {
            pane.update(cx, |pane, cx| pane.inline_ai_finished(request, outcome, cx));
        };
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        let Some(resolved) = self.ai_resolve_model_for(&conv_id) else {
            deliver(Err(InlineAiFailure::NoProvider), cx);
            return;
        };
        let provider = resolved.provider.clone();
        let api_key: Option<SecretString> = if provider.has_api_key() {
            match self.ai_api_key(provider.id()) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked) => {
                    self.security_begin(Vec::new(), cx);
                    deliver(Err(InlineAiFailure::VaultLocked), cx);
                    return;
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(super::security::SecurityPending::AiSecrets, cx);
                    deliver(Err(InlineAiFailure::VaultLocked), cx);
                    return;
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    deliver(Err(InlineAiFailure::Failed(reason)), cx);
                    return;
                }
            }
        } else {
            None
        };

        let context = self.ai_inline_context(session, &pane, cx);
        let full_prompt = if include_recent_output {
            let tail = pane.read(cx).tail_text(30, 4_000);
            let trimmed = tail.text.trim();
            if trimmed.is_empty() {
                prompt
            } else {
                let redacted = shellune_core::redact::redact_sensitive_text(trimmed, &[]).text;
                format!("{prompt}\n\nRecent terminal output (redacted):\n```\n{redacted}\n```")
            }
        } else {
            prompt
        };
        let mut chat = ChatRequest::new(full_prompt)
            .with_system_prompt(inline_command_system_prompt(&context))
            .with_model_override(resolved.model);
        if let Some(max_out) = provider.max_output_limit() {
            chat = chat.with_max_tokens(max_out);
        }
        if let Some(effort) = provider.reasoning_effort() {
            chat = chat.with_reasoning_effort(effort);
        }

        let (sender, receiver) = oneshot::channel();
        std::thread::spawn(move || {
            let client = AiClient::new();
            let mut text = String::new();
            let result = client.stream_chat(&provider, api_key.as_ref(), &chat, cancel, |event| {
                if let StreamEvent::TextDelta(delta) = event {
                    text.push_str(&delta);
                }
            });
            let outcome = result.map(|response| {
                if response.content.is_empty() {
                    text
                } else {
                    response.content
                }
            });
            let _ = sender.send(outcome);
        });
        cx.spawn(async move |_view, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            let outcome = match result {
                // A cancelled request belongs to a card that closed or asked again.
                Err(AiError::Cancelled) => return,
                Err(error) => Err(InlineAiFailure::Failed(short_inline_reason(
                    &error.to_string(),
                ))),
                Ok(text) => match parse_inline_command_response(&text) {
                    Ok(answer) => Ok(InlineAiSuggestion {
                        risk: inline_command_risk(answer.risk, &answer.command),
                        command: answer.command,
                        explanation: answer.explanation,
                    }),
                    Err(_) => Err(InlineAiFailure::Unusable),
                },
            };
            let _ = cx.update(|cx| {
                pane.update(cx, |pane, cx| pane.inline_ai_finished(request, outcome, cx));
            });
        })
        .detach();
    }

    /// Escalates a terminal inline-AI prompt into the docked AI chat panel without auto-sending.
    pub(super) fn ai_escalate_inline_prompt(
        &mut self,
        session_id: SessionId,
        prompt: String,
        include_recent_output: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        self.open_ai_panel(cx);
        if include_recent_output {
            self.ai_attach_session_recent_output(session_id, cx);
        }
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.clone()
            && !prompt.trim().is_empty()
        {
            area.update(cx, |area, cx| area.replace_all(&prompt, cx));
        }
        cx.notify();
    }

    /// What the model is told about the terminal an inline request comes from (R3):
    /// the shell, the operating system, the working directory and, for a saved host,
    /// its desensitized metadata - never a user name or a credential.
    fn ai_inline_context(
        &self,
        session: SessionId,
        pane: &Entity<crate::app::terminal::TerminalPane>,
        cx: &App,
    ) -> InlineCommandContext {
        let cwd = pane.read(cx).directory();
        let kind = self.workspace.session(session).map(|s| s.kind().clone());
        match kind {
            Some(SessionKind::Local { shell }) => {
                let program = shell.unwrap_or_else(|| {
                    shellune_terminal::shell::platform_default()
                        .program()
                        .to_owned()
                });
                InlineCommandContext {
                    shell: Some(shell_display_name(&program)),
                    os: Some(local_os_name().to_owned()),
                    cwd,
                    host: None,
                }
            }
            Some(
                SessionKind::Remote { host }
                | SessionKind::Telnet { host }
                | SessionKind::Serial { host }
                | SessionKind::Rdp { host }
                | SessionKind::Vnc { host },
            ) => InlineCommandContext {
                shell: None,
                os: self.platforms.get(&host).cloned(),
                cwd,
                host: self
                    .book
                    .connection(host)
                    .map(|record| HostMetadataContext::from_connection(&record)),
            },
            None => InlineCommandContext {
                cwd,
                ..InlineCommandContext::default()
            },
        }
    }

    /// Clears transient UI overlays (confirm bars, rename input, slash dismissal,
    /// keyboard reply index) without discarding draft-owned state (`editing_turn`,
    /// `edit_snapshot`, `preview_chip`), which [`Self::ai_sync_composer_draft`] saves
    /// and restores per conversation.
    pub(super) fn ai_reset_non_draft_transient_ui(&mut self) {
        self.ai_panel.history_question = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.slash_highlight = 0;
        self.ai_panel.slash_dismissed_text = None;
        self.ai_panel.mention_dismissed_text = None;
        self.ai_panel.reset_mention_navigation();
        self.ai_panel.keyboard_reply = None;
    }

    /// Clears transient AI panel UI state (confirm bars, rename input, edit mode,
    /// chip preview, slash popover dismissal) without touching conversation history.
    pub(super) fn ai_reset_transient_ui(&mut self) {
        self.ai_cancel_file_reads(None);
        self.ai_reset_non_draft_transient_ui();
        self.ai_panel.editing_turn = None;
        self.ai_panel.edit_snapshot = None;
        self.ai_panel.set_preview_chip(None);
    }

    /// Synchronizes the active composer draft (`prompt`, `context`, `preview_chip`,
    /// `editing_turn`) with `next_conv_id` so switching conversations or hosts never
    /// leaks chips or draft text across scopes (R4).
    pub(super) fn ai_sync_composer_draft(&mut self, next_conv_id: &str, cx: &mut Context<Self>) {
        if self.ai_panel.draft_conversation.as_deref() == Some(next_conv_id) {
            return;
        }
        self.ai_cancel_file_reads(None);
        self.ai_panel.preview_scroll.set_offset(Default::default());
        self.ai_panel.preview_format = false;
        self.ai_panel.mention_directory = None;
        self.ai_panel.chip_scroll.set_offset(Default::default());
        self.ai_panel.in_chat_find_last_query.clear();
        self.ai_panel.inspector = None;
        if let Some(prev_conv) = self.ai_panel.draft_conversation.take() {
            let prev_text = self
                .ai_panel
                .prompt
                .as_ref()
                .map(|area| area.read(cx).text().to_owned())
                .unwrap_or_default();
            let prev_editing = self
                .ai_panel
                .editing_turn
                .as_ref()
                .filter(|(conv, _)| conv == &prev_conv)
                .map(|(_, idx)| *idx);
            let prev_draft = AiComposerDraft {
                text: prev_text,
                context: self.ai_panel.context.take(),
                preview_chip: self.ai_panel.preview_chip.take(),
                editing_turn: prev_editing,
                edit_snapshot: self.ai_panel.edit_snapshot.take(),
            };
            if prev_draft.text.is_empty()
                && prev_draft.context.is_empty()
                && prev_draft.editing_turn.is_none()
            {
                self.ai_panel.drafts.remove(&prev_conv);
            } else {
                self.ai_panel.drafts.insert(prev_conv, prev_draft);
            }
        }

        let loaded = self
            .ai_panel
            .drafts
            .get(next_conv_id)
            .cloned()
            .unwrap_or_default();
        self.ai_panel.context = loaded.context.into();
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        self.ai_panel.preview_chip = loaded
            .preview_chip
            .filter(|idx| *idx < self.ai_panel.context.len());
        self.ai_panel.editing_turn = loaded
            .editing_turn
            .map(|idx| (next_conv_id.to_owned(), idx));
        self.ai_panel.edit_snapshot = loaded.edit_snapshot;
        self.ai_panel.slash_dismissed_text = None;
        self.ai_panel.slash_highlight = 0;
        self.ai_panel.mention_dismissed_text = None;
        self.ai_panel.reset_mention_navigation();
        if let Some(area) = self.ai_panel.prompt.clone() {
            let text = loaded.text.clone();
            area.update(cx, |area, cx| area.replace_all(&text, cx));
        }
        self.ai_panel.prompt_has_text = !loaded.text.trim().is_empty();
        self.ai_panel.prompt_slash_active = loaded.text.trim_start().starts_with('/');
        self.ai_panel.prompt_mention_active = parse_ai_mention_token(&loaded.text).is_some();
        self.ai_panel.draft_conversation = Some(next_conv_id.to_owned());
    }

    /// Handles one Escape step inside the AI panel (fullscreen, modal, or side panel)
    /// in strict priority order: narrow sidebar drawer -> slash menu -> in-chat find
    /// -> chip preview -> rename bar -> edit turn (restoring snapshot) -> delete/clear
    /// confirm bars (R2, R4, R10).
    pub(super) fn ai_handle_escape_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.destination() == Destination::Ai
            && self.ai_panel.sidebar_search.as_ref().is_some_and(|search| {
                search.read(cx).focus_handle().is_focused(window)
                    && search.read(cx).text().is_empty()
            })
        {
            self.ai_panel.sidebar_cursor = None;
            self.ai_panel.sidebar_drawer_open = false;
            self.focus_ai_prompt_pending = true;
            cx.notify();
            return true;
        }
        if self.workspace.destination() == Destination::Ai && self.ai_panel.sidebar_drawer_open {
            self.ai_panel.sidebar_drawer_open = false;
            cx.notify();
            return true;
        }
        let conv_id = self.ai_conversation_id();
        // The window captures Escape before focused children. Leave the review
        // without closing the enclosing panel or answering the pending call.
        if self.ai_panel.streams.get(&conv_id).is_some_and(|stream| {
            stream
                .current_approval
                .as_ref()
                .is_some_and(|pending| pending.review_focus.contains_focused(window, cx))
                || stream
                    .current_multi_file_approval
                    .as_ref()
                    .is_some_and(|batch| batch.review_focus.contains_focused(window, cx))
        }) && let Some(area) = self.ai_panel.prompt.as_ref()
        {
            window.focus(area.read(cx).focus_handle());
            return true;
        }
        if self.ai_panel.history_question.is_some() {
            self.answer_history_question(false, cx);
            return true;
        }
        if self.ai_suggestion_key("escape", window, cx) {
            return true;
        }
        if self.ai_panel.inspector.is_some() {
            self.ai_close_inspector(window, cx);
            return true;
        }
        if self.ai_panel.in_chat_find_open {
            self.ai_close_in_chat_find(cx);
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                window.focus(area.read(cx).focus_handle());
            }
            return true;
        }
        if self.ai_panel.preview_chip.is_some() {
            self.ai_panel.set_preview_chip(None);
            if let Some(area) = &self.ai_panel.prompt {
                window.focus(area.read(cx).focus_handle());
            }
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
            self.ai_cancel_edit_turn(cx);
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                window.focus(area.read(cx).focus_handle());
            }
            return true;
        }
        false
    }

    /// Handles Escape on `Settings -> Workspace -> AI providers` for inline confirm
    /// bars, model dropdown and the provider editor form (R2, R4, R5).
    pub(super) fn ai_settings_handle_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::settings::Item;
        if self.chat_models.is_none() && self.workspace.destination() != Destination::Settings {
            return false;
        }
        // Rules may have several open forms. Escape returns to navigation;
        // only each form's own Save or Cancel should consume its draft.
        if self.chat_models.is_none() && !self.settings_nav.shows_item(Item::AiProviders) {
            return false;
        }
        if self.ai_provider_leave.is_some() {
            self.keep_ai_provider_editor(window, cx);
            return true;
        }
        if let Some(editor) = self.ai_provider_editor.as_mut()
            && editor.model_dropdown_open
        {
            self.set_provider_models_open(false, cx);
            return true;
        }
        if self.chat_models.is_some() {
            self.remember_ai_provider_editor_focus(window, cx);
            self.leave_chat_models(cx);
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
    /// beside a terminal, or as the full-screen `Destination::Ai` workspace (R1).
    pub fn open_ai_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        if self.side_panel_context() {
            // Preserve active terminal scope when docking to the side panel.
            self.ai_panel.fullscreen_thread_override = None;
            self.show_side_panel_tab(super::SessionSidePanel::Ai, cx);
            return;
        }
        if self.notes_editor_shown()
            && self.notes_ask_before(crate::app::notes::LeaveEditor::OpenAi, cx)
        {
            return;
        }
        self.ai_prepare_for_display(cx);
        self.open_fullscreen_destination(Destination::Ai, cx);
        cx.notify();
    }

    /// Readies the AI surface about to be shown: the composer exists, the draft and
    /// transcript follow the active conversation, and the composer takes the keyboard.
    pub(super) fn ai_prepare_for_display(&mut self, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conversation, cx);
        self.ai_panel.sync_transcript(&conversation, slack);
        self.focus_ai_prompt_pending = true;
    }

    /// Whether the session's AI side panel is currently drawn on screen (R3: allows coexistence with SFTP/Monitor).
    pub(super) fn ai_side_panel_drawn(&self) -> bool {
        self.ai_enabled && self.right_dock_tool_drawn(crate::app::workbench::DockTool::Ai)
    }

    /// Before the full-screen AI docks beside the terminal: the conversation on the
    /// page becomes the one the terminal's panel shows, even one chosen from another
    /// scope in the full-screen list, so docking continues the same conversation with
    /// its draft and place (R4).
    pub(super) fn ai_keep_conversation_for_dock(&mut self) {
        let conversation = self.ai_conversation_id();
        self.ai_panel.fullscreen_thread_override = None;
        let scope = self.ai_scope_key();
        if conversation != scope
            && (self.ai_history.get(&conversation).is_some()
                || self.ai_panel.streams.contains_key(&conversation)
                || self.ai_panel.draft_threads.contains(&conversation))
        {
            self.ai_panel.active_threads.insert(scope, conversation);
        }
    }

    /// Opens the AI tab of the session side panel, or closes the panel when it
    /// already shows the AI (R1).
    pub fn toggle_ai_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        self.ai_panel.fullscreen_thread_override = None;
        self.toggle_side_panel_tab(super::SessionSidePanel::Ai, cx);
    }

    /// Explicitly attaches one Runbook note as an AI context chip (deduplicated) and opens AI (R3, R5).
    pub fn attach_note_to_ai(&mut self, note_id: NoteId, cx: &mut Context<Self>) {
        if !self.ai_enabled || !self.notes_enabled {
            return;
        }
        let Some(note) = self.notes.get(note_id).cloned() else {
            return;
        };
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let locale = self.workspace.locale();
        let added = self
            .ai_panel
            .push_context_chip_dedup(ContextChip::Note(NoteContext::from_note(&note)));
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
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let label = self.active.map(|id| self.tab_trusted_title(id));
        let added = self
            .ai_panel
            .push_context_chip_dedup(ContextChip::SelectedTerminalText {
                label,
                text,
                unredacted: false,
            });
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
                copy::ai_for(self.workspace.locale()).no_terminal_output_toast,
                None,
                cx,
            );
            return;
        }
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let lines = bounded.lines_returned.max(text.lines().count().max(1));
        let label = self.active.map(|id| self.tab_trusted_title(id));
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::RecentTerminalOutput {
                label,
                lines,
                text,
                unredacted: false,
            })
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

    /// Explicitly attaches the active terminal's most recent failed command block
    /// (exit code != 0) as a redacted, previewable chip (zero implicit scraping, R8/R10).
    pub fn ai_attach_latest_failed_block(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let Some((block_id, _code, _preview, cwd)) = self.ai_latest_failed_block(cx) else {
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            self.toast(Tone::Info, wb.ai_quick_attach_no_error, None, cx);
            return;
        };
        self.ai_attach_failed_block(block_id, cwd, cx);
    }

    /// Both actions on a suggestion refer to the exact command shown there.
    fn ai_attach_failed_block(
        &mut self,
        block_id: CommandBlockId,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.ai_enabled {
            return false;
        }
        let Some(block) = self
            .ai_empty_terminal_pane()
            .and_then(|pane| pane.read(cx).command_block(block_id))
        else {
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            self.toast(Tone::Info, wb.ai_quick_attach_no_error, None, cx);
            return false;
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
                cwd: block.cwd.or(cwd),
                unredacted: false,
            },
            cx,
        );
        true
    }

    /// Attaches one OSC 133/633 command block explicitly to the pending AI turn (deduplicated, R5, R6).
    pub fn ai_attach_command_block(&mut self, block: CommandBlockContext, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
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

    /// Explicitly attaches one specific terminal session's recent output lines
    /// (last 100 lines, bounded to `MAX_CONTEXT_CHIP_CHARS`) as a desensitized chip (R7).
    pub fn ai_attach_session_recent_output(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let Some(pane) = self.pane_for(session_id).cloned() else {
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
                copy::ai_for(self.workspace.locale()).no_terminal_output_toast,
                None,
                cx,
            );
            return;
        }
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let lines = bounded.lines_returned.max(text.lines().count().max(1));
        let label = Some(self.tab_trusted_title(session_id));
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::RecentTerminalOutput {
                label,
                lines,
                text,
                unredacted: false,
            })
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

    /// Attaches desensitized metadata for one saved host by id (zero credentials, R7).
    pub fn ai_attach_host_metadata_by_id(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let Some(record) = self.book.connection(host_id) else {
            self.toast(
                Tone::Warning,
                copy::ai_for(self.workspace.locale()).no_host_toast,
                None,
                cx,
            );
            return;
        };
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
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
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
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
        let Some(note) = self.notes.get(note_id).cloned() else {
            return;
        };
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        if !self
            .ai_panel
            .push_context_chip_dedup(ContextChip::Note(NoteContext::from_note(&note)))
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

    /// Selects which configured provider (using its default model) the active conversation uses (R2, R5).
    #[allow(dead_code)]
    pub fn ai_select_provider(&mut self, provider_id: AiProviderId, cx: &mut Context<Self>) {
        if let Some(model) = self
            .ai_providers
            .get(provider_id)
            .map(|provider| provider.model().to_owned())
        {
            self.ai_select_provider_and_model(provider_id, model, cx);
        }
    }

    /// Selects `(provider_id, model)` for the active conversation, persisting immediately
    /// when the thread exists in `ai_history.json` and without aborting any active stream (R2).
    pub fn ai_select_provider_and_model(
        &mut self,
        provider_id: AiProviderId,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.ai_providers.get(provider_id) else {
            return;
        };
        let effective_model = if model.trim().is_empty() {
            provider.model().to_owned()
        } else {
            model.trim().to_owned()
        };
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .draft_models
            .insert(conv_id.clone(), (provider_id, effective_model.clone()));
        if self.ai_history.get(&conv_id).is_some() {
            let _ = self.ai_history.set_conversation_model(
                &conv_id,
                Some(provider_id),
                Some(effective_model),
            );
        }
        self.ai_panel.clear_start_error_for(&conv_id);
        cx.notify();
    }

    /// Resolves the effective `(provider, model)` for `conv_id` with graceful fallback
    /// notice if a previously persisted provider or model was removed (R2).
    fn ai_resolve_model_for(&self, conv_id: &str) -> Option<AiResolvedModel<'_>> {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let stored_conv = self.ai_history.get(conv_id);
        let (preferred_pid, preferred_model) =
            if let Some((pid, model)) = self.ai_panel.draft_models.get(conv_id) {
                (Some(*pid), Some(model.clone()))
            } else if let Some(conv) = stored_conv
                && (conv.provider_id.is_some() || conv.model.is_some())
            {
                (conv.provider_id, conv.model.clone())
            } else {
                (None, None)
            };

        if let Some(pid) = preferred_pid {
            if let Some(provider) = self.ai_providers.get(pid) {
                if let Some(model) = preferred_model {
                    if provider.has_model(&model) {
                        return Some(AiResolvedModel {
                            provider,
                            model,
                            fallback_notice: None,
                        });
                    }
                    let fallback = provider.model().to_owned();
                    let notice = copy::fill(
                        strings.model_fallback_model,
                        &[
                            ("missing", model.as_str()),
                            ("provider", provider.name()),
                            ("model", fallback.as_str()),
                        ],
                    );
                    return Some(AiResolvedModel {
                        provider,
                        model: fallback,
                        fallback_notice: Some(notice),
                    });
                }
                return Some(AiResolvedModel {
                    provider,
                    model: provider.model().to_owned(),
                    fallback_notice: None,
                });
            }
            // Persisted provider was removed -> fall back smoothly to default provider.
            let default_provider = self.ai_providers.default_provider()?;
            let fallback_model = default_provider.model().to_owned();
            let notice = copy::fill(
                strings.model_fallback_provider,
                &[
                    ("provider", default_provider.name()),
                    ("model", fallback_model.as_str()),
                ],
            );
            return Some(AiResolvedModel {
                provider: default_provider,
                model: fallback_model,
                fallback_notice: Some(notice),
            });
        }

        let default_provider = self.ai_providers.default_provider()?;
        let model = preferred_model
            .filter(|m| default_provider.has_model(m))
            .unwrap_or_else(|| default_provider.model().to_owned());
        Some(AiResolvedModel {
            provider: default_provider,
            model,
            fallback_notice: None,
        })
    }

    /// Whether `conv_id` is in Troubleshooting Assistant mode (`true`) or Pure Chat (`false`) (R3).
    #[must_use]
    pub(super) fn ai_assistant_mode_for(&self, conv_id: &str) -> bool {
        if let Some(mode) = self.ai_panel.draft_assistant_modes.get(conv_id) {
            return *mode;
        }
        self.ai_history
            .get(conv_id)
            .and_then(|conv| conv.assistant_mode)
            .unwrap_or(false)
    }

    /// Switches the active conversation between Troubleshooting Assistant and Pure Chat (R3).
    ///
    /// Switching to Pure Chat immediately cancels any pending tool approval and clears
    /// per-session non-high-risk tool allowances for this conversation.
    pub fn ai_set_assistant_mode(&mut self, assistant_mode: bool, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .draft_assistant_modes
            .insert(conv_id.clone(), assistant_mode);
        if self.ai_history.get(&conv_id).is_some() {
            let _ = self
                .ai_history
                .set_conversation_assistant_mode(&conv_id, Some(assistant_mode));
        }
        if !assistant_mode {
            self.ai_panel.clear_session_allowed_tools(&conv_id);
            if self.ai_panel.streams.get(&conv_id).is_some_and(|s| {
                s.assistant_mode || s.current_approval.is_some() || s.running_tool.is_some()
            }) {
                self.ai_cancel_stream_for(&conv_id, cx);
            }
        }
        cx.notify();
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

    /// The active conversation thread id within the current view/scope (R4).
    #[must_use]
    pub(super) fn ai_conversation_id(&self) -> String {
        if self.workspace.destination() == Destination::Ai
            && let Some(override_id) = self.ai_panel.fullscreen_thread_override.as_ref()
            && (self.ai_history.get(override_id).is_some()
                || self.ai_panel.streams.contains_key(override_id)
                || self.ai_panel.draft_threads.contains(override_id))
        {
            return override_id.clone();
        }
        let scope = self.ai_scope_key();
        if let Some(active_id) = self.ai_panel.active_threads.get(&scope)
            && (self.ai_history.get(active_id).is_some()
                || self.ai_panel.streams.contains_key(active_id)
                || self.ai_panel.draft_threads.contains(active_id)
                || active_id == &scope)
        {
            return active_id.clone();
        }
        if let Some(latest) = self.ai_history.threads_for_scope(&scope).first() {
            return latest.id.clone();
        }
        self.ai_history.initial_thread(scope)
    }

    /// Scope key associated with `conv_id` (falling back to the active workspace scope).
    #[must_use]
    fn ai_scope_for_conversation(&self, conv_id: &str) -> String {
        if let Some(conv) = self.ai_history.get(conv_id) {
            return conv.effective_scope().to_owned();
        }
        if let Some(stream) = self.ai_panel.streams.get(conv_id) {
            return stream.scope.clone();
        }
        self.ai_scope_key()
    }

    /// Allocates a brand-new conversation thread in memory without persisting an empty
    /// thread to `ai_history.json` until the first message is actually sent (R4).
    pub fn ai_new_thread(&mut self, cx: &mut Context<Self>) -> String {
        let prev_conv = self.ai_conversation_id();
        let prev_mode = self.ai_assistant_mode_for(&prev_conv);
        let scope = self.ai_scope_key();
        let mut thread_id = new_draft_thread_id();
        while self.ai_history.get(&thread_id).is_some()
            || self.ai_panel.draft_threads.contains(&thread_id)
        {
            thread_id = new_draft_thread_id();
        }
        self.ai_panel.draft_threads.insert(thread_id.clone());
        self.ai_panel
            .active_threads
            .insert(scope, thread_id.clone());
        if self.workspace.destination() == Destination::Ai {
            self.ai_panel.fullscreen_thread_override = Some(thread_id.clone());
        }
        self.ai_panel
            .draft_assistant_modes
            .insert(thread_id.clone(), prev_mode);
        self.ai_sync_composer_draft(&thread_id, cx);
        self.ai_reset_non_draft_transient_ui();
        self.drop_ai_pickers();
        self.ai_panel.transcript_conversation = Some(thread_id.clone());
        self.ai_panel.jump_to_bottom();
        self.focus_ai_prompt_pending = true;
        cx.notify();
        thread_id
    }

    /// Switches the current scope to an existing conversation thread (R4).
    pub fn ai_select_thread(&mut self, thread_id: String, cx: &mut Context<Self>) {
        let target_scope = self
            .ai_history
            .get(&thread_id)
            .map(|c| c.effective_scope().to_owned())
            .unwrap_or_else(|| self.ai_scope_key());
        let current_scope = self.ai_scope_key();
        self.ai_panel
            .active_threads
            .insert(target_scope.clone(), thread_id.clone());
        if self.workspace.destination() == Destination::Ai {
            if target_scope == current_scope {
                self.ai_panel.fullscreen_thread_override = None;
            } else {
                self.ai_panel.fullscreen_thread_override = Some(thread_id.clone());
            }
        } else {
            self.ai_panel.fullscreen_thread_override = None;
        }
        self.ai_sync_composer_draft(&thread_id, cx);
        self.ai_reset_non_draft_transient_ui();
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
        self.ai_panel.history_question = None;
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

    /// Deletes one conversation thread by id, cancelling any stream running in it first
    /// without disturbing other concurrent streams (R4).
    pub fn ai_delete_thread(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let _ = self.ai_panel.cancel_conversation(thread_id);
        let deleted = self.ai_history.delete_thread(thread_id);
        self.ai_panel.draft_threads.remove(thread_id);
        self.ai_panel.draft_models.remove(thread_id);
        self.ai_panel.draft_assistant_modes.remove(thread_id);
        self.ai_panel.drafts.remove(thread_id);
        if self.ai_panel.draft_conversation.as_deref() == Some(thread_id) {
            self.ai_panel.draft_conversation = None;
            self.ai_panel.context.clear();
            self.ai_panel.set_preview_chip(None);
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                area.update(cx, |area, cx| area.replace_all("", cx));
            }
        }
        if self.ai_panel.fullscreen_thread_override.as_deref() == Some(thread_id) {
            self.ai_panel.fullscreen_thread_override = None;
        }
        self.ai_panel.prune_turn_metadata(thread_id, 0);
        self.ai_panel
            .active_threads
            .retain(|_, active| active.as_str() != thread_id);
        self.ai_panel.clear_start_error_for(thread_id);
        self.ai_panel.last_requests.remove(thread_id);
        self.ai_reset_transient_ui();
        self.drop_ai_pickers();
        let next_conv = self.ai_conversation_id();
        self.ai_sync_composer_draft(&next_conv, cx);
        self.ai_panel.transcript_conversation = Some(next_conv);
        self.ai_panel.jump_to_bottom();
        if deleted && self.ai_history.write_problem().is_none() {
            self.toast(
                Tone::Positive,
                copy::ai_for(self.workspace.locale()).toast_thread_deleted,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Opens the in-chat search bar and focuses its field (R4).
    pub fn ai_open_in_chat_find(&mut self, cx: &mut Context<Self>) {
        let placeholder = copy::ai_for(self.workspace.locale()).in_chat_find_placeholder;
        let field = self
            .ai_panel
            .in_chat_find
            .get_or_insert_with(|| {
                let field = cx.new(|cx| {
                    let mut field = TextField::new(placeholder, cx);
                    field.set_leading_icon(Icon::Search, cx);
                    field
                });
                cx.observe(&field, |_, _, cx| cx.notify()).detach();
                field
            })
            .clone();
        field.update(cx, |field, cx| {
            field.set_placeholder(placeholder, cx);
            field.select_all(cx);
        });
        self.focus_ai_prompt_pending = false;
        self.ai_panel.in_chat_find_open = true;
        self.ai_inline_focus_pending = Some(field.read(cx).focus_handle().clone());
        cx.notify();
    }

    /// Closes the in-chat search bar and clears its highlight (R4).
    pub fn ai_close_in_chat_find(&mut self, cx: &mut Context<Self>) {
        self.ai_panel.in_chat_find_open = false;
        self.ai_panel.in_chat_find_active = 0;
        self.ai_panel.in_chat_find_last_query.clear();
        self.ai_panel.in_chat_find_reveal = false;
        if let Some(field) = self.ai_panel.in_chat_find.as_ref() {
            field.update(cx, |f, cx| f.set_text("", cx));
        }
        cx.notify();
    }

    /// Steps the active in-chat find match by `delta` (`+1` next, `-1` prev) and scrolls
    /// the transcript so the matched message is in view.
    fn ai_step_in_chat_find(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(query) = self.ai_in_chat_find_query(cx) else {
            return;
        };
        let conv_id = self.ai_conversation_id();
        let total: usize = self
            .ai_history
            .get(&conv_id)
            .map(|conv| conv.messages.iter().map(|m| ai_find_count(m, &query)).sum())
            .unwrap_or(0);
        if total == 0 {
            self.ai_panel.in_chat_find_active = 0;
            return;
        }
        let current = self.ai_panel.in_chat_find_active % total;
        let next = if delta >= 0 {
            (current + (delta as usize)) % total
        } else {
            let back = delta.unsigned_abs() % total;
            (current + total - back) % total
        };
        self.ai_panel.in_chat_find_active = next;
        self.ai_panel.in_chat_find_reveal = true;
        cx.notify();
    }

    /// Active non-empty in-chat search query, if the bar is open (R4).
    fn ai_in_chat_find_query(&self, cx: &App) -> Option<String> {
        if !self.ai_panel.in_chat_find_open {
            return None;
        }
        let query = self
            .ai_panel
            .in_chat_find
            .as_ref()?
            .read(cx)
            .text()
            .trim()
            .to_owned();
        (!query.is_empty()).then_some(query)
    }

    /// Exports the current conversation thread to a user-chosen `.md` file (R4).
    pub fn ai_export_conversation_markdown(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        let Some(conv) = self.ai_history.get(&conv_id).cloned() else {
            return;
        };
        if conv.messages.is_empty() {
            return;
        }
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let title = conv
            .display_title()
            .unwrap_or_else(|| strings.panel_title.to_owned());
        let markdown = format_conversation_markdown(&title, &conv);
        let directory = shellune_storage::home_directory().unwrap_or_else(|| PathBuf::from("."));
        let slug: String = title
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .take(48)
            .collect();
        let file_name = format!(
            "{}.md",
            if slug.trim_matches('-').is_empty() {
                "conversation"
            } else {
                slug.trim_matches('-')
            }
        );
        let answer = cx.prompt_for_new_path(&directory, Some(&file_name));
        cx.spawn(async move |this, cx| {
            let chosen = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            if let Some(path) = chosen {
                let _ = this.update(cx, |view, cx| {
                    let strings = copy::ai_for(view.workspace.locale());
                    match std::fs::write(&path, markdown) {
                        Ok(()) => {
                            let file = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .map(str::to_owned)
                                .unwrap_or_else(|| path.display().to_string());
                            view.toast(
                                Tone::Positive,
                                copy::fill(strings.toast_exported_md, &[("file", file.as_str())]),
                                None,
                                cx,
                            );
                        }
                        Err(error) => {
                            let reason = error.to_string();
                            view.toast(
                                Tone::Danger,
                                copy::fill(strings.export_failed, &[("reason", reason.as_str())]),
                                None,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Saves the entire current conversation thread as a new Runbook note (R4).
    pub fn ai_export_conversation_as_note(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        let Some(conv) = self.ai_history.get(&conv_id).cloned() else {
            return;
        };
        if conv.messages.is_empty() {
            return;
        }
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let title = conv
            .display_title()
            .unwrap_or_else(|| strings.panel_title.to_owned());
        let markdown = format_conversation_markdown(&title, &conv);
        let scope = conv
            .effective_scope()
            .strip_prefix("host:")
            .and_then(parse_host_id)
            .map_or(NoteScope::Global, |host_id| NoteScope::Host { host_id });
        let body: String = markdown
            .chars()
            .take(shellune_core::MAX_NOTE_BODY_CHARS)
            .collect();
        match self
            .notes
            .create(title.clone(), vec!["ai-chat".to_owned()], scope, body)
        {
            Ok(_) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::fill(
                        strings.toast_thread_saved_note,
                        &[("title", title.as_str())],
                    ),
                    None,
                    cx,
                );
            }
            Err(problem) => {
                let text = problem.text(locale);
                self.toast(Tone::Danger, text, None, cx);
            }
        }
        cx.notify();
    }

    /// The currently selected provider for the active conversation (or configured default).
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn active_ai_provider(&self) -> Option<&AiProviderConfig> {
        let conv_id = self.ai_conversation_id();
        let preferred_id = self
            .ai_panel
            .draft_models
            .get(&conv_id)
            .map(|(pid, _)| *pid)
            .or_else(|| {
                self.ai_history
                    .get(&conv_id)
                    .and_then(|conv| conv.provider_id)
            });
        preferred_id
            .and_then(|id| self.ai_providers.get(id))
            .or_else(|| self.ai_providers.default_provider())
    }

    pub(super) fn ensure_ai_prompt_field(&mut self, cx: &mut Context<Self>) {
        if self.ai_panel.prompt.is_some() {
            return;
        }
        let placeholder = copy::ai_for(self.workspace.locale()).prompt_placeholder;
        let metrics = self.metrics();
        let area = cx.new(|cx| {
            let mut area = TextArea::new("", metrics.scale(AI_PROMPT_MAX_HEIGHT), cx);
            area.set_tab_stop(true);
            area.set_placeholder(placeholder, cx);
            area.set_frameless(true, cx);
            area
        });
        // Fix leading-whitespace slash-command detection (R2) and `@` mention detection (R7).
        cx.observe(&area, |this, area, cx| {
            let text = area.read(cx).text();
            let has_text = !text.trim().is_empty();
            let slash_active = text.trim_start().starts_with('/');
            let prefix = area.read(cx).completion_prefix();
            let mention_active = prefix.and_then(parse_ai_mention_token).is_some();
            let suggestion = if slash_active {
                Some(text)
            } else if mention_active {
                prefix
            } else {
                None
            };
            if this.ai_panel.suggestion_prefix.as_deref() != suggestion {
                this.ai_panel.suggestion_prefix = suggestion.map(str::to_owned);
                this.ai_panel.slash_dismissed_text = None;
                this.ai_panel.slash_highlight = 0;
                this.ai_panel.slash_scroll.set_offset(Default::default());
                this.ai_panel.slash_scroll.scroll_to_item(0);
                this.ai_panel.mention_dismissed_text = None;
                this.ai_panel.reset_mention_navigation();
            }
            let send_toggled = has_text != this.ai_panel.prompt_has_text;
            let slash_changed = slash_active || this.ai_panel.prompt_slash_active;
            let mention_changed = mention_active || this.ai_panel.prompt_mention_active;
            let prompt_tokens = estimate_tokens(text);
            let tokens_changed = prompt_tokens != this.ai_panel.prompt_estimated_tokens;
            this.ai_panel.prompt_has_text = has_text;
            this.ai_panel.prompt_slash_active = slash_active;
            this.ai_panel.prompt_mention_active = mention_active;
            this.ai_panel.prompt_estimated_tokens = prompt_tokens;
            this.ai_sync_mention_directory(mention_active, cx);
            if send_toggled || slash_changed || mention_changed || tokens_changed {
                cx.notify();
            }
        })
        .detach();
        let transcript = self
            .ai_panel
            .transcript_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let view_weak = cx.weak_entity();
        area.update(cx, |area, _cx| {
            area.on_tab(move |back, window, _app| {
                if back {
                    window.focus(&transcript);
                }
                back
            });
            area.on_paste_image(move |image, app| {
                let _ = view_weak.update(app, |view, cx| {
                    view.ai_attach_pasted_image(image, cx);
                });
            });
        });
        self.ai_panel.prompt = Some(area);
    }

    /// Decodes a clipboard image and attaches it to the active AI conversation as a
    /// multimodal [`shellune_ai::ContextChip::Image`] pill.
    pub(crate) fn ai_attach_pasted_image(&mut self, image: gpui::Image, cx: &mut Context<Self>) {
        use base64::Engine as _;
        use image::ImageDecoder as _;

        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let existing_images = self
            .ai_panel
            .context
            .chips()
            .iter()
            .filter(|c| matches!(c, ContextChip::Image(_)))
            .count();
        if existing_images >= shellune_ai::MAX_IMAGES_PER_TURN {
            self.toast(
                Tone::Warning,
                copy::fill(
                    wb.ai_image_limit_reached,
                    &[("max", &shellune_ai::MAX_IMAGES_PER_TURN.to_string())],
                ),
                None,
                cx,
            );
            return;
        }
        let Some(raster_fmt) = (match image.format {
            gpui::ImageFormat::Png => Some(image::ImageFormat::Png),
            gpui::ImageFormat::Jpeg => Some(image::ImageFormat::Jpeg),
            gpui::ImageFormat::Webp => Some(image::ImageFormat::WebP),
            gpui::ImageFormat::Gif => Some(image::ImageFormat::Gif),
            gpui::ImageFormat::Bmp => Some(image::ImageFormat::Bmp),
            gpui::ImageFormat::Tiff => Some(image::ImageFormat::Tiff),
            gpui::ImageFormat::Svg => None,
        }) else {
            self.toast(Tone::Warning, wb.ai_image_invalid, None, cx);
            return;
        };
        let Ok(decoder) = image::ImageReader::with_format(
            std::io::Cursor::new(image.bytes.as_slice()),
            raster_fmt,
        )
        .into_decoder() else {
            self.toast(Tone::Warning, wb.ai_image_invalid, None, cx);
            return;
        };
        let (orig_w, orig_h) = decoder.dimensions();
        if orig_w == 0 || orig_h == 0 {
            self.toast(Tone::Warning, wb.ai_image_invalid, None, cx);
            return;
        }
        // Keep native PNG/JPEG/WebP/GIF bytes directly when within bounds; normalize
        // BMP/TIFF (or oversized images) to PNG so every vision API accepts them.
        let (media_type, encoded_bytes, final_w, final_h) = match image.format {
            gpui::ImageFormat::Png
                if image.bytes.len() <= shellune_ai::MAX_IMAGE_ATTACHMENT_BYTES =>
            {
                ("image/png", image.bytes.clone(), orig_w, orig_h)
            }
            gpui::ImageFormat::Jpeg
                if image.bytes.len() <= shellune_ai::MAX_IMAGE_ATTACHMENT_BYTES =>
            {
                ("image/jpeg", image.bytes.clone(), orig_w, orig_h)
            }
            gpui::ImageFormat::Webp
                if image.bytes.len() <= shellune_ai::MAX_IMAGE_ATTACHMENT_BYTES =>
            {
                ("image/webp", image.bytes.clone(), orig_w, orig_h)
            }
            gpui::ImageFormat::Gif
                if image.bytes.len() <= shellune_ai::MAX_IMAGE_ATTACHMENT_BYTES =>
            {
                ("image/gif", image.bytes.clone(), orig_w, orig_h)
            }
            _ => {
                let Ok(mut dyn_img) = image::DynamicImage::from_decoder(decoder) else {
                    self.toast(Tone::Warning, wb.ai_image_invalid, None, cx);
                    return;
                };
                if orig_w > 2048 || orig_h > 2048 {
                    dyn_img = dyn_img.resize(2048, 2048, image::imageops::FilterType::Triangle);
                }
                let (w, h) = (dyn_img.width(), dyn_img.height());
                let mut png = Vec::new();
                if dyn_img
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .is_err()
                {
                    self.toast(Tone::Warning, wb.ai_image_invalid, None, cx);
                    return;
                }
                ("image/png", png, w, h)
            }
        };
        if encoded_bytes.len() > shellune_ai::MAX_IMAGE_ATTACHMENT_BYTES {
            self.toast(Tone::Warning, wb.ai_image_too_large, None, cx);
            return;
        }
        let base64_data = base64::engine::general_purpose::STANDARD.encode(&encoded_bytes);
        let attachment = shellune_ai::ImageAttachment {
            media_type: media_type.to_owned(),
            base64_data,
            width: Some(final_w),
            height: Some(final_h),
            byte_len: encoded_bytes.len(),
            label: Some(wb.ai_image_pasted_label.to_owned()),
        };
        self.ai_panel
            .push_context_chip_dedup(ContextChip::Image(attachment));
        cx.notify();
    }

    /// Closes any drop-down the AI panel opened.
    pub(super) fn drop_ai_pickers(&mut self) {
        self.ai_panel.sidebar_menu_target = None;
        self.ai_panel.inspector = None;
        if matches!(
            self.open_picker_kind(),
            Some(
                PickerKind::AiProvider
                    | PickerKind::AiThread
                    | PickerKind::AiHistoryActions
                    | PickerKind::AiAttach
                    | PickerKind::AiMore
                    | PickerKind::AiSaveNote(_)
                    | PickerKind::AiReplyActions(_)
                    | PickerKind::AiUserMessage(_)
                    | PickerKind::AiCodeMore(..)
                    | PickerKind::AiHostRule
            )
        ) {
            self.open_picker = None;
        }
    }

    /// Matching `/` slash commands (built-in + user custom templates) for the current
    /// composer text, or empty when inactive or dismissed (R2, R4).
    fn ai_slash_matches(&self, cx: &App) -> Vec<AiSlashCommand> {
        let Some(area) = self.ai_panel.prompt.as_ref() else {
            return Vec::new();
        };
        let raw = area.read(cx).text();
        if area.read(cx).completion_prefix() != Some(raw)
            || self.ai_panel.slash_dismissed_text.as_deref() == Some(raw)
        {
            return Vec::new();
        }
        let trimmed = raw.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains('\n') || trimmed.contains(' ') {
            return Vec::new();
        }
        let query = trimmed[1..].to_lowercase();
        let mut all = ai_builtin_slash_commands(self.workspace.locale());
        for tpl in self.ai_providers.book().slash_templates() {
            all.push(AiSlashCommand {
                name: tpl.command.clone(),
                desc: tpl.title.clone(),
                kind: AiSlashKind::Prompt(tpl.prompt.clone()),
            });
        }
        all.into_iter()
            .filter(|cmd| {
                query.is_empty()
                    || cmd.name.to_lowercase().contains(&query)
                    || cmd.desc.to_lowercase().contains(&query)
            })
            .collect()
    }

    /// Applies a chosen `/` slash command in the AI composer (R2, R4).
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
                    area.update(cx, |area, cx| area.replace_all(&prompt, cx));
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
            AiSlashKind::CompactChat => {
                if let Some(area) = self.ai_panel.prompt.clone() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                    window.focus(area.read(cx).focus_handle());
                }
                let conv_id = self.ai_conversation_id();
                self.ai_summarize_and_compact(conv_id, cx);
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
                self.ask_history_question(AiHistoryAction::Clear, cx);
            }
        }
        cx.notify();
    }

    fn ai_attach_file_target(&mut self, target: AiMentionFileTarget, cx: &mut Context<Self>) {
        match target {
            AiMentionFileTarget::Local {
                path,
                session_label,
            } => self.ai_read_local_file(path, session_label, cx),
            AiMentionFileTarget::Sftp {
                session_id,
                remote_path,
            } => self.start_remote_ai_file_attach(session_id, remote_path, cx),
        }
    }

    /// Attaches one saved snippet as a `ContextChip::Snippet` (R5).
    pub(crate) fn ai_attach_snippet(&mut self, snippet_id: SnippetId, cx: &mut Context<Self>) {
        let Some(snippet) = self.snippets.get(snippet_id).cloned() else {
            return;
        };
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let chip = ContextChip::Snippet(SnippetContext::from_snippet(&snippet));
        if !self.ai_panel.push_context_chip_dedup(chip) {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Resolves where `ai.streaming_elsewhere.jump` can navigate for another active
    /// stream, or `None` when the streaming conversation cannot be focused from here (R4).
    fn ai_streaming_jump_target(&self) -> Option<AiStreamJumpTarget> {
        let current_conv = self.ai_conversation_id();
        let stream = self.ai_panel.other_active_stream(&current_conv)?;
        let conv_id = stream.conversation_id.clone();
        let scope = stream.scope.clone();
        if scope == self.ai_scope_key() || self.workspace.destination() == Destination::Ai {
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

    /// Jumps to a session/thread where another stream is currently running (R4).
    pub fn ai_jump_to_streaming_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.ai_streaming_jump_target() else {
            return;
        };
        match target {
            AiStreamJumpTarget::SameScopeThread { scope, conv_id } => {
                self.ai_panel.active_threads.insert(scope, conv_id.clone());
                if self.workspace.destination() == Destination::Ai {
                    self.ai_panel.fullscreen_thread_override = Some(conv_id.clone());
                }
                self.ai_sync_composer_draft(&conv_id, cx);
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
            let strings = copy::ai_for(self.workspace.locale());
            area.update(cx, |area, cx| {
                let draft = area.text();
                let examples = [
                    strings.example_one,
                    strings.example_two,
                    strings.example_three,
                ];
                if draft.trim().is_empty() || examples.contains(&draft) {
                    area.replace_all(text, cx);
                } else if !draft.lines().any(|line| line.trim() == text) {
                    let separator = if draft.ends_with('\n') { "" } else { "\n" };
                    area.replace_all(&format!("{draft}{separator}{text}"), cx);
                }
            });
            window.focus(area.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Records a wheel movement so subsequent streaming updates respect the reading position.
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
        self.ai_panel.note_user_scroll(next, slack);
    }

    /// The composer stop button belongs only to the conversation on screen.
    pub fn ai_cancel_stream(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conv_id) {
            self.ai_cancel_stream_for(&conv_id, cx);
        }
    }

    /// Cancels one specific conversation's stream and clears its per-session tool grants.
    fn ai_cancel_stream_for(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        if let Some(active) = self.ai_panel.cancel_conversation(conv_id) {
            self.ai_panel
                .mark_unfinished(&active.conversation_id, None, false);
            let visible = active.conversation_id == self.ai_conversation_id();
            if !active.partial.trim().is_empty() || !active.tool_records.is_empty() {
                let mut msg = AiHistoryMessage::assistant(active.partial, now_unix(), true)
                    .with_model(active.model_name.clone())
                    .with_tool_records(active.tool_records);
                if let Some(plan) = active.plan.filter(|p| p.steps.len() >= 2) {
                    msg = msg.with_plan(plan);
                }
                if let Some(usage) = active.accumulated_usage {
                    msg = msg.with_usage(AiStoredUsage {
                        input_units: usage.input_tokens,
                        output_units: usage.output_tokens,
                        total_units: usage.total_tokens,
                    });
                }
                self.ai_history.push_message_in_scope(
                    active.conversation_id.clone(),
                    Some(active.scope),
                    None, // The next turn may already use a different provider.
                    msg,
                );
                if !active.thinking.trim().is_empty()
                    && let Some(msg_id) =
                        self.ai_history
                            .get(&active.conversation_id)
                            .and_then(|conv| {
                                let idx = conv.messages.len().checked_sub(1)?;
                                conv.message_id_at(idx)
                            })
                {
                    self.ai_panel
                        .turn_thinking
                        .insert((active.conversation_id.clone(), msg_id), active.thinking);
                }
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

    /// Cancels every active stream across all conversations (used on module disable / clear all).
    pub(super) fn ai_cancel_all_streams(&mut self, cx: &mut Context<Self>) {
        let conv_ids: Vec<String> = self.ai_panel.streams.keys().cloned().collect();
        for conv_id in conv_ids {
            self.ai_cancel_stream_for(&conv_id, cx);
        }
    }

    /// Clears only the messages inside the current conversation while preserving its
    /// thread title, scope, model binding, and assistant mode (R4).
    pub fn ai_clear_current_conversation(&mut self, cx: &mut Context<Self>) {
        let conv_id = self.ai_conversation_id();
        let _ = self.ai_panel.cancel_conversation(&conv_id);
        let _ = self
            .ai_history
            .clear_conversation_messages(&conv_id, now_unix());
        self.ai_panel.prune_turn_metadata(&conv_id, 0);
        self.drop_ai_pickers();
        self.ai_reset_transient_ui();
        self.ai_panel.clear_start_error_for(&conv_id);
        self.ai_panel.last_requests.remove(&conv_id);
        self.ai_panel.transcript_conversation = Some(conv_id);
        self.ai_panel.jump_to_bottom();
        if self.ai_history.write_problem().is_none() {
            self.toast(
                Tone::Positive,
                copy::ai_ux::ai_ux_for(self.workspace.locale()).history_cleared_one,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Clears all device-local AI conversation history, cancelling every active stream first (R4).
    pub fn ai_clear_all_history(&mut self, cx: &mut Context<Self>) {
        let _ = self.ai_panel.cancel_active();
        self.ai_history.clear_all();
        self.ai_panel.turn_contexts.clear();
        self.ai_panel.turn_thinking.clear();
        self.ai_panel.thinking_expanded.clear();
        self.ai_panel.tool_cards_expanded.clear();
        self.ai_panel.active_threads.clear();
        self.ai_panel.draft_threads.clear();
        self.ai_panel.draft_models.clear();
        self.ai_panel.draft_assistant_modes.clear();
        self.ai_panel.fullscreen_thread_override = None;
        self.ai_panel.drafts.clear();
        self.ai_panel.draft_conversation = None;
        self.ai_panel.clear_start_error();
        self.ai_panel.last_requests.clear();
        self.drop_ai_pickers();
        self.ai_reset_transient_ui();
        self.ai_panel.pending_clear_all = false;
        self.ai_panel.transcript_conversation = None;
        self.ai_panel.jump_to_bottom();
        if self.ai_history.write_problem().is_none() {
            self.toast(
                Tone::Positive,
                copy::ai_for(self.workspace.locale()).toast_history_cleared,
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Loads an existing user message into the composer for Edit & Resend,
    /// snapshotting the current draft and strictly restoring that turn's chips
    /// (clearing chips when the edited turn had none) (R4).
    pub fn ai_start_edit_turn(
        &mut self,
        msg_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conv_id)
            || self.ai_compact_busy.contains(&conv_id)
        {
            return;
        }
        self.ai_sync_composer_draft(&conv_id, cx);
        let Some((msg_id, text)) = self.ai_history.get(&conv_id).and_then(|conv| {
            let msg = conv.messages.get(msg_idx)?;
            if msg.role != AiMessageRole::User {
                return None;
            }
            let mid = conv.message_id_at(msg_idx)?;
            Some((mid, msg.content.clone()))
        }) else {
            return;
        };
        self.ai_cancel_file_reads(None);
        self.ensure_ai_prompt_field(cx);
        if self.ai_panel.editing_turn.is_none() {
            let current_text = self
                .ai_panel
                .prompt
                .as_ref()
                .map(|area| area.read(cx).text().to_owned())
                .unwrap_or_default();
            self.ai_panel.edit_snapshot = Some((current_text, self.ai_panel.context.clone()));
        }
        // Strictly load target turn's chips (or clear if it had none — never bleed unrelated chips).
        self.ai_panel.context = self
            .ai_panel
            .turn_contexts
            .get(&(conv_id.clone(), msg_id))
            .cloned()
            .unwrap_or_default()
            .into();
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        self.ai_panel.set_preview_chip(None);
        self.ai_panel.editing_turn = Some((conv_id, msg_idx));
        self.ai_panel.history_question = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.slash_dismissed_text = None;
        self.ai_panel.mention_dismissed_text = None;
        self.ai_panel.reset_mention_navigation();
        if let Some(area) = self.ai_panel.prompt.clone() {
            area.update(cx, |area, cx| area.replace_all(&text, cx));
            window.focus(area.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Cancels an active Edit & Resend turn and restores the pre-edit composer snapshot (R4).
    pub fn ai_cancel_edit_turn(&mut self, cx: &mut Context<Self>) {
        if self.ai_panel.editing_turn.take().is_some() {
            self.ai_cancel_file_reads(None);
            let (restored_text, restored_ctx) =
                self.ai_panel.edit_snapshot.take().unwrap_or_default();
            self.ai_panel.context = restored_ctx.into();
            if !self.notes_enabled {
                self.ai_panel.strip_note_chips();
            }
            self.ai_panel.set_preview_chip(None);
            if let Some(area) = self.ai_panel.prompt.as_ref() {
                area.update(cx, |area, cx| area.replace_all(&restored_text, cx));
            }
            cx.notify();
        }
    }

    /// Regenerates a completed assistant reply by truncating from `msg_idx` onward
    /// and re-sending the preceding user turn without duplicating it in history (R4).
    pub fn ai_regenerate_message(&mut self, msg_idx: usize, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conv_id)
            || self.ai_compact_busy.contains(&conv_id)
        {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let scope = self.ai_scope_for_conversation(&conv_id);
        let Some((user_msg_id, user_prompt)) = self.ai_history.get(&conv_id).and_then(|conv| {
            let msg = conv.messages.get(msg_idx)?;
            if msg.role != AiMessageRole::Assistant || msg.cancelled {
                return None;
            }
            conv.messages[..msg_idx]
                .iter()
                .enumerate()
                .rev()
                .find(|(_, m)| m.role == AiMessageRole::User)
                .and_then(|(i, m)| Some((conv.message_id_at(i)?, m.content.clone())))
        }) else {
            return;
        };
        let chips = self
            .ai_panel
            .turn_contexts
            .get(&(conv_id.clone(), user_msg_id))
            .cloned()
            .or_else(|| {
                self.ai_panel
                    .last_requests
                    .get(&conv_id)
                    .filter(|last| last.prompt == user_prompt)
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

    /// Sends a continuation prompt when the last assistant reply stopped early due to
    /// output length or content policy (R2).
    pub fn ai_continue_truncated(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conv_id)
            || self.ai_compact_busy.contains(&conv_id)
        {
            return;
        }
        let scope = self.ai_scope_for_conversation(&conv_id);
        let prompt = copy::ai_for(self.workspace.locale())
            .continue_prompt
            .to_owned();
        let _ = self.ai_dispatch(
            conv_id,
            scope,
            prompt,
            ExplicitContext::new(),
            AiDispatchMode::NewTurn,
            cx,
        );
        cx.notify();
    }

    /// Switches the active conversation to Pure Chat and retries the last failed turn
    /// when a model rejected tool definitions (R3).
    pub fn ai_switch_pure_chat_and_retry(&mut self, cx: &mut Context<Self>) {
        self.ai_set_assistant_mode(false, cx);
        self.ai_retry_last(cx);
    }

    /// Sends the current prompt + explicitly attached context chips for the active
    /// conversation on a background thread (concurrent across conversations, R2–R4).
    pub fn ai_send_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let conv_id = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conv_id)
            || self.ai_compact_busy.contains(&conv_id)
        {
            return;
        }
        self.ai_sync_composer_draft(&conv_id, cx);
        if !self.ai_panel.incoming_files.is_empty() {
            self.toast(
                Tone::Info,
                copy::ai_ux::ai_ux_for(self.workspace.locale()).wait_files,
                None,
                cx,
            );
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
        let context = self.ai_panel.context.take();
        let scope = self.ai_scope_for_conversation(&conv_id);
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
        match self.ai_dispatch(conv_id.clone(), scope, prompt_text, context, mode, cx) {
            Ok(()) => {
                self.ai_panel.editing_turn = None;
                self.ai_panel.edit_snapshot = None;
                self.ai_panel.set_preview_chip(None);
                self.ai_panel.slash_dismissed_text = None;
                self.ai_panel.slash_highlight = 0;
                self.ai_panel.mention_dismissed_text = None;
                self.ai_panel.reset_mention_navigation();
                self.ai_panel.prompt_mention_active = false;
                self.ai_panel.drafts.remove(&conv_id);
                if let Some(area) = self.ai_panel.prompt.as_ref() {
                    area.update(cx, |area, cx| area.replace_all("", cx));
                }
            }
            Err(context) => self.ai_panel.context = context.into(),
        }
        cx.notify();
    }

    /// Sends the last turn again - its prompt and its chips - after it failed or was
    /// stopped, reusing the failed user turn in place without duplicating it (R4).
    pub fn ai_retry_last(&mut self, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let conversation = self.ai_conversation_id();
        if self.ai_panel.is_streaming_conversation(&conversation)
            || self.ai_compact_busy.contains(&conversation)
        {
            return;
        }
        if !self.notes_enabled {
            self.ai_panel.strip_note_chips();
        }
        let scope = self.ai_scope_for_conversation(&conversation);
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

    /// Builds the system prompt for `scope` and `assistant_mode`, layering Shellune's
    /// default guidance, Assistant internal tool instructions (only in Assistant mode),
    /// global operational rules, and any host-specific system rule (R2, R3).
    fn ai_system_prompt_for(&self, scope: &str, assistant_mode: bool) -> String {
        let mut sections = vec![DEFAULT_SYSTEM_PROMPT.to_owned()];
        if assistant_mode {
            let mut assistant_section = String::from(
                "You are running in Troubleshooting Assistant mode with access to Shellune's built-in internal tools. \
                 Read-only tools execute automatically with secret redaction; write, command-execution, SFTP mutation, \
                 and host-connection tools pause for explicit human approval. \
                 Never ask the user to paste secrets or attempt to inspect Vault credentials.",
            );
            if let Some(sid) = self.active {
                let title = self.tab_trusted_title(sid);
                assistant_section.push_str(&format!(
                    "\nCurrent active session: session_id=\"{sid}\" ({title})."
                ));
            }
            sections.push(assistant_section);
        }
        if let Some(global_rule) = self
            .ai_providers
            .book()
            .global_system_prompt()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sections.push(format!("Global operational rules:\n{global_rule}"));
        }
        if let Some(host_id) = scope.strip_prefix("host:").and_then(parse_host_id)
            && let Some(host_rule) = self
                .ai_providers
                .book()
                .host_system_prompt(host_id)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            sections.push(format!("Host-specific operational rules:\n{host_rule}"));
        }
        sections.join("\n\n")
    }

    /// Internal and External MCP tool specifications exposed to the model for the active
    /// conversation: strictly empty in Pure Chat (zero tools), or the canonical built-in
    /// catalog plus enabled, connected, and session-active External MCP Client tools
    /// (`mcp__<slug>__<tool>`) in Troubleshooting Assistant mode (R3, R5, R7, R8, R11).
    #[cfg(test)]
    pub(crate) fn ai_tool_specs_for_mode(&self, assistant_mode: bool) -> Vec<AiToolSpec> {
        let conv_id = self.ai_conversation_id();
        self.ai_tool_specs_for_conversation(&conv_id, assistant_mode)
    }

    pub(crate) fn ai_tool_specs_for_conversation(
        &self,
        conv_id: &str,
        assistant_mode: bool,
    ) -> Vec<AiToolSpec> {
        if !assistant_mode {
            return Vec::new();
        }
        let mut specs: Vec<AiToolSpec> = tool_catalog_for(self.notes_enabled)
            .into_iter()
            .map(|def| AiToolSpec::new(def.name, def.description, def.input_schema))
            .collect();
        if self.ai_ext_mcp_session_disabled.contains(conv_id) {
            return specs;
        }
        let muted = self.ai_ext_mcp_muted_servers.get(conv_id);
        for route in self.ext_mcp.active_tool_routes() {
            if muted.is_some_and(|set| set.contains(&route.server_id)) {
                continue;
            }
            let desc = if route.tool.description.trim().is_empty() {
                format!(
                    "[External MCP: {}] Invoke tool '{}'.",
                    route.server_name, route.raw_tool_name
                )
            } else {
                format!(
                    "[External MCP: {}] {}",
                    route.server_name, route.tool.description
                )
            };
            specs.push(AiToolSpec::new(
                route.namespaced_name,
                desc,
                route.tool.input_schema,
            ));
        }
        specs
    }

    /// Summarizes older turns of `conv_id` using the active AI provider and compacts the
    /// thread so context stays within `MAX_HISTORY_TURNS_SENT`. Preserves the original
    /// transcript completely untouched if summarization fails or returns empty text (R8).
    pub(crate) fn ai_summarize_and_compact(&mut self, conv_id: String, cx: &mut Context<Self>) {
        if self.ai_compact_busy.contains(&conv_id)
            || self.ai_panel.is_streaming_conversation(&conv_id)
        {
            return;
        }
        let Some(conv) = self.ai_history.get(&conv_id) else {
            return;
        };
        let Some(split_idx) = ai_compact_split_index(&conv.messages) else {
            return;
        };
        let original_len = conv.messages.len();

        #[cfg(test)]
        if let Some(mock) = self.ai_compact_mock_result.take() {
            match mock {
                Ok(summary) if !summary.trim().is_empty() => {
                    self.ai_apply_compacted_summary(
                        &conv_id,
                        split_idx,
                        original_len,
                        &summary,
                        cx,
                    );
                }
                Ok(_) => {
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    self.toast(
                        Tone::Danger,
                        copy::fill(
                            wb.ai_summarize_compact_failed,
                            &[("reason", "empty summary")],
                        ),
                        None,
                        cx,
                    );
                }
                Err(reason) => {
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    self.toast(
                        Tone::Danger,
                        copy::fill(wb.ai_summarize_compact_failed, &[("reason", &reason)]),
                        None,
                        cx,
                    );
                }
            }
            cx.notify();
            return;
        }

        let Some(resolved) = self.ai_resolve_model_for(&conv_id) else {
            let reason = copy::ai_for(self.workspace.locale()).no_providers;
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            self.toast(
                Tone::Danger,
                copy::fill(wb.ai_summarize_compact_failed, &[("reason", reason)]),
                None,
                cx,
            );
            cx.notify();
            return;
        };
        let provider = resolved.provider.clone();
        let model_name = resolved.model;
        let api_key: Option<SecretString> = if provider.has_api_key() {
            match self.ai_api_key(provider.id()) {
                Ok(key) => key,
                Err(AiVaultKeyError::Locked | AiVaultKeyError::Opening) => {
                    let reason = copy::ai_for(self.workspace.locale()).vault_locked_body;
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    self.toast(
                        Tone::Danger,
                        copy::fill(wb.ai_summarize_compact_failed, &[("reason", reason)]),
                        None,
                        cx,
                    );
                    cx.notify();
                    return;
                }
                Err(AiVaultKeyError::Problem(reason)) => {
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    self.toast(
                        Tone::Danger,
                        copy::fill(wb.ai_summarize_compact_failed, &[("reason", &reason)]),
                        None,
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };

        let redact = self.ai_redact_context();
        let mut transcript = String::new();
        for msg in &conv.messages[..split_idx] {
            let role = match msg.role {
                AiMessageRole::User => "User",
                AiMessageRole::Assistant => "Assistant",
            };
            let content = if redact {
                redact_sensitive_text_with_secret(&msg.content, None).text
            } else {
                msg.content.clone()
            };
            transcript.push_str(role);
            transcript.push_str(":\n");
            transcript.push_str(&content);
            transcript.push_str("\n\n");
        }
        let summary_request = ChatRequest::new(format!(
            "Summarize the following earlier conversation turns concisely for continuing the session. \
             Preserve goals, hostnames/paths, commands run, key findings, decisions, and open issues. \
             Do not invent facts or include secrets.\n\n{transcript}"
        ))
        .with_system_prompt(
            "You are a concise technical session summarizer. Return plain Markdown bullet points.",
        )
        .with_model_override(model_name);

        self.ai_compact_busy.insert(conv_id.clone());
        cx.notify();

        let (tx, rx) = oneshot::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            let client = AiClient::new();
            let cancel = Arc::new(AtomicBool::new(false));
            let mut collected = String::new();
            let result = client.stream_chat(
                &provider,
                api_key.as_ref(),
                &summary_request,
                cancel,
                |event| {
                    if let StreamEvent::TextDelta(delta) = event {
                        collected.push_str(&delta);
                    }
                },
            );
            let outcome = match result {
                Ok(_) if !collected.trim().is_empty() => Ok(collected.trim().to_owned()),
                Ok(_) => Err("model returned an empty summary".to_owned()),
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(outcome);
        });

        let conv_id_task = conv_id;
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.ai_compact_busy.remove(&conv_id_task);
                let wb = copy::workbench_ux::workbench_ux_for(view.workspace.locale());
                match outcome {
                    Ok(Ok(summary)) => {
                        view.ai_apply_compacted_summary(
                            &conv_id_task,
                            split_idx,
                            original_len,
                            &summary,
                            cx,
                        );
                    }
                    Ok(Err(reason)) => {
                        view.toast(
                            Tone::Danger,
                            copy::fill(wb.ai_summarize_compact_failed, &[("reason", &reason)]),
                            None,
                            cx,
                        );
                    }
                    Err(_) => {
                        view.toast(
                            Tone::Danger,
                            copy::fill(
                                wb.ai_summarize_compact_failed,
                                &[("reason", "summarization cancelled")],
                            ),
                            None,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ai_apply_compacted_summary(
        &mut self,
        conv_id: &str,
        split_idx: usize,
        expected_len: usize,
        summary: &str,
        cx: &mut Context<Self>,
    ) {
        if self.ai_panel.is_streaming_conversation(conv_id) {
            return;
        }
        let Some(conv) = self.ai_history.get(conv_id) else {
            return;
        };
        if conv.messages.len() != expected_len || split_idx == 0 || split_idx > conv.messages.len()
        {
            return;
        }
        let scope = conv.effective_scope().to_owned();
        let provider_id = conv.provider_id;
        let original_title = conv.title.is_none().then(|| conv.display_title()).flatten();
        let tail: Vec<AiHistoryMessage> = conv.messages[split_idx..].to_vec();
        let now = now_unix();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        // Start compacted history with a paired [User(prefix), Assistant(summary)] exchange
        // and enforce strict User/Assistant alternation across any remaining tail messages
        // so Anthropic Messages API and strict providers always accept follow-up turns (R8).
        let mut compacted = vec![
            AiHistoryMessage::user(wb.ai_summarize_compact_prefix.to_owned(), now),
            AiHistoryMessage::assistant(summary.trim().to_owned(), now, false),
        ];
        for msg in tail {
            if let Some(prev) = compacted.last_mut()
                && prev.role == msg.role
            {
                if !msg.content.trim().is_empty() {
                    if !prev.content.trim().is_empty() {
                        prev.content.push_str("\n\n");
                    }
                    prev.content.push_str(&msg.content);
                }
            } else {
                compacted.push(msg);
            }
        }
        self.ai_history.update(|book| {
            book.clear_conversation_messages(conv_id, now);
            if let Some(title) = original_title {
                // Without a title all compacted threads would share the same
                // summary prefix in the history list.
                book.rename_thread(conv_id, title);
            }
            for msg in compacted {
                book.push_message_in_scope(conv_id, Some(scope.clone()), provider_id, msg);
            }
        });
        self.ai_panel.turn_contexts.retain(|(c, _), _| c != conv_id);
        self.ai_auto_compact_attempted.remove(conv_id);
        self.toast(
            Tone::Positive,
            wb.ai_summarize_compact_done.to_owned(),
            None,
            cx,
        );
    }

    /// Starts one turn of `conv_id` with `prompt_text` and `context`.
    fn ai_dispatch(
        &mut self,
        conv_id: String,
        scope: String,
        prompt_text: String,
        context: ExplicitContext,
        mode: AiDispatchMode,
        cx: &mut Context<Self>,
    ) -> Result<(), ExplicitContext> {
        let Some(resolved) = self.ai_resolve_model_for(&conv_id) else {
            let reason = copy::ai_for(self.workspace.locale()).no_providers;
            self.ai_panel.set_start_error(conv_id, reason);
            cx.notify();
            return Err(context);
        };
        let provider = resolved.provider.clone();
        let model_name = resolved.model;
        let assistant_mode = self.ai_assistant_mode_for(&conv_id);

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

        // Chip-only turns keep `content` empty so subsequent turns never inject
        // synthetic chip summary labels into `User request:` (R4).
        let redact = self.ai_redact_context();
        let history: Vec<ChatMessage> = self.ai_history.update(|book| {
            match mode {
                AiDispatchMode::Regenerate { truncate_from }
                | AiDispatchMode::EditTurn { truncate_from } => {
                    if let Some(id) = book
                        .get(&conv_id)
                        .and_then(|thread| thread.message_id_at(truncate_from))
                    {
                        book.truncate_from(&conv_id, truncate_from);
                        self.ai_panel.prune_turn_metadata(&conv_id, id);
                    }
                }
                AiDispatchMode::Retry => {
                    book.pop_trailing_cancelled_assistant(&conv_id);
                }
                AiDispatchMode::NewTurn => {}
            }
            let thread = book.get(&conv_id);
            let trailing_user = thread.and_then(|thread| {
                let (last, prior) = thread.messages.split_last()?;
                if last.role != AiMessageRole::User {
                    return None;
                }
                match mode {
                    AiDispatchMode::Regenerate { .. } => Some(prior.len()),
                    AiDispatchMode::Retry if last.content == prompt_text => Some(prior.len()),
                    _ => None,
                }
            });
            let history =
                build_chat_history(thread, trailing_user, &self.ai_panel.turn_contexts, redact);
            let message = AiHistoryMessage::user(prompt_text.clone(), now_unix())
                .with_context_labels(context_labels);
            if matches!(
                mode,
                AiDispatchMode::Regenerate { .. } | AiDispatchMode::Retry
            ) {
                book.ensure_last_user_turn(
                    &conv_id,
                    Some(scope.clone()),
                    Some(provider.id()),
                    message,
                );
            } else {
                book.push_message_in_scope(
                    &conv_id,
                    Some(scope.clone()),
                    Some(provider.id()),
                    message,
                );
            }
            book.set_conversation_model(&conv_id, Some(provider.id()), Some(model_name.clone()));
            book.set_conversation_assistant_mode(&conv_id, Some(assistant_mode));
            history
        });
        self.ai_panel.draft_threads.remove(&conv_id);

        // Key turn_contexts by stable message_id (safe across >200-message pruning, R4).
        if !context.is_empty()
            && let Some(user_msg_id) = self.ai_history.get(&conv_id).and_then(|conv| {
                let idx = conv.messages.len().checked_sub(1)?;
                conv.message_id_at(idx)
            })
        {
            self.ai_panel
                .turn_contexts
                .insert((conv_id.clone(), user_msg_id), context.clone());
        }

        // Kept per conversation so Retry stays strictly isolated.
        self.ai_panel.last_requests.insert(
            conv_id.clone(),
            AiLastRequest {
                conversation_id: conv_id.clone(),
                prompt: prompt_text.clone(),
                chips: context.clone(),
                failure: None,
                retryable: false,
                unsupported_tools: false,
                failure_kind: None,
            },
        );
        self.ai_panel.history_question = None;
        self.ai_panel.renaming_thread = None;
        self.ai_panel.set_preview_chip(None);
        self.drop_ai_pickers();
        self.ai_panel.transcript_conversation = Some(conv_id.clone());
        self.ai_panel.jump_to_bottom();

        let assembled_user = assemble_user_prompt(&prompt_text, &context, redact);
        let images = context.images();
        let mut wire_messages = history;
        wire_messages.push(ChatMessage::user(assembled_user).with_images(images));
        let system_prompt = self.ai_system_prompt_for(&scope, assistant_mode);

        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id = self.ai_panel.next_request_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let session_id = self.active;
        self.ai_panel.clear_start_error_for(&conv_id);
        let stream_state = AiStreamState::new(
            request_id,
            cancel,
            conv_id.clone(),
            scope,
            session_id,
            provider,
            model_name,
            api_key,
            assistant_mode,
            system_prompt,
            wire_messages,
        );
        self.ai_panel.streams.insert(conv_id.clone(), stream_state);
        self.ai_launch_stream_round(conv_id, cx);
        cx.notify();
        Ok(())
    }

    /// Launches one HTTP streaming round for `conv_id` using its current `wire_messages`.
    fn ai_launch_stream_round(&mut self, conv_id: String, cx: &mut Context<Self>) {
        let tools = self
            .ai_panel
            .streams
            .get(&conv_id)
            .map(|s| self.ai_tool_specs_for_conversation(&conv_id, s.assistant_mode))
            .unwrap_or_default();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let mut notify_auto_compacted = false;

        let (request_id, cancel, provider, api_key, request) = {
            let Some(stream) = self.ai_panel.streams.get_mut(&conv_id) else {
                return;
            };
            let window_tokens = stream
                .provider
                .effective_context_window_tokens(Some(&stream.model_name));
            if compact_wire_messages_for_window(
                &stream.system_prompt,
                &mut stream.wire_messages,
                tools.len(),
                window_tokens,
                stream.last_round_usage.map(|u| u.total_tokens),
                wb.ai_summarize_compact_prefix,
            )
            .is_some()
            {
                stream.last_round_usage = None;
                stream.wire_compactions = stream.wire_compactions.saturating_add(1);
                notify_auto_compacted = stream.wire_compactions == 1;
            }
            stream.round_partial.clear();
            stream.running_tool = None;
            let req_id = self.ai_panel.next_request_id;
            self.ai_panel.next_request_id = self.ai_panel.next_request_id.wrapping_add(1);
            stream.request_id = req_id;
            let mut req = ChatRequest::new("")
                .with_system_prompt(stream.system_prompt.clone())
                .with_history(stream.wire_messages.clone())
                .with_model_override(stream.model_name.clone())
                .with_tools(tools);
            if let Some(max_out) = stream.provider.max_output_limit() {
                req = req.with_max_tokens(max_out);
            }
            if let Some(effort) = stream.provider.reasoning_effort() {
                req = req.with_reasoning_effort(effort);
            }
            (
                req_id,
                Arc::clone(&stream.cancel),
                stream.provider.clone(),
                stream.api_key.clone(),
                req,
            )
        };
        if notify_auto_compacted {
            self.toast(Tone::Info, wb.ai_auto_compacted_wire.to_owned(), None, cx);
        }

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
                    StreamEvent::ToolCallDelta {
                        name,
                        arguments_delta,
                        ..
                    } => {
                        if name.is_some() || !arguments_delta.is_empty() {
                            worker_queue.push(AiStreamMsg::ToolCallDelta {
                                name,
                                bytes: arguments_delta.len(),
                            });
                        }
                    }
                    StreamEvent::Done { .. } => {}
                },
            );
            worker_queue.push(AiStreamMsg::Finished(result));
            worker_queue.close();
        });

        let conv_for_task = conv_id;
        cx.spawn(async move |view, cx| {
            while let Some(batch) = queue.next_batch().await {
                let keep_going = view
                    .update(cx, |this, cx| {
                        this.handle_ai_stream_batch(&conv_for_task, request_id, batch, cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_ai_stream_batch(
        &mut self,
        conv_id: &str,
        request_id: u64,
        batch: Vec<AiStreamMsg>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut saw_delta = false;
        let mut finished_result: Option<Result<StreamResponse, AiError>> = None;
        for msg in batch {
            match msg {
                AiStreamMsg::ThinkingDelta(delta) => {
                    let Some(active) = self.ai_panel.streams.get_mut(conv_id) else {
                        return false;
                    };
                    if active.request_id != request_id {
                        return false;
                    }
                    active.thinking.push_str(&delta);
                    saw_delta = true;
                }
                AiStreamMsg::Delta(delta) => {
                    let Some(active) = self.ai_panel.streams.get_mut(conv_id) else {
                        return false;
                    };
                    if active.request_id != request_id {
                        return false;
                    }
                    active.streaming_tool_name = None;
                    active.streaming_tool_bytes = 0;
                    active.round_partial.push_str(&delta);
                    active.partial.push_str(&delta);
                    saw_delta = true;
                }
                AiStreamMsg::ToolCallDelta { name, bytes } => {
                    let Some(active) = self.ai_panel.streams.get_mut(conv_id) else {
                        return false;
                    };
                    if active.request_id != request_id {
                        return false;
                    }
                    if let Some(tool_name) = name.filter(|s| !s.trim().is_empty()) {
                        active.streaming_tool_name = Some(tool_name);
                        active.streaming_tool_bytes = bytes;
                    } else {
                        active.streaming_tool_bytes =
                            active.streaming_tool_bytes.saturating_add(bytes);
                    }
                    saw_delta = true;
                }
                AiStreamMsg::Finished(result) => {
                    finished_result = Some(result);
                }
            }
        }

        if let Some(result) = finished_result {
            return self.handle_ai_stream_msg(
                conv_id,
                request_id,
                AiStreamMsg::Finished(result),
                cx,
            );
        }

        if !saw_delta {
            return true;
        }

        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let visible_conv = self.ai_conversation_id();
        let Some(active) = self.ai_panel.streams.get_mut(conv_id) else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        let visible = active.conversation_id == visible_conv;
        if !visible {
            return true;
        }

        let now = Instant::now();
        let paint_now = active
            .last_paint
            .is_none_or(|prev| now.saturating_duration_since(prev) >= AI_STREAM_PAINT_INTERVAL);
        if paint_now {
            active.last_paint = Some(now);
            active.paint_scheduled = false;
            self.ai_panel.sync_transcript(&visible_conv, slack);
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
            let conv_owned = conv_id.to_owned();
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(remaining).await;
                let _ = view.update(cx, |this, cx| {
                    let Some(active) = this.ai_panel.streams.get_mut(&conv_owned) else {
                        return;
                    };
                    if active.request_id != request_id {
                        return;
                    }
                    active.paint_scheduled = false;
                    active.last_paint = Some(Instant::now());
                    let visible_conv = this.ai_conversation_id();
                    if conv_owned == visible_conv {
                        let slack = this.metrics().scale(AI_FOLLOW_SLACK);
                        this.ai_panel.sync_transcript(&visible_conv, slack);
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
        conv_id: &str,
        request_id: u64,
        msg: AiStreamMsg,
        cx: &mut Context<Self>,
    ) -> bool {
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let visible_conv = self.ai_conversation_id();
        let Some(active) = self.ai_panel.streams.get_mut(conv_id) else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        let visible = active.conversation_id == visible_conv;
        match msg {
            AiStreamMsg::ThinkingDelta(delta) => {
                active.thinking.push_str(&delta);
                if visible {
                    self.ai_panel.sync_transcript(&visible_conv, slack);
                    let _ = self.ai_panel.new_content();
                    cx.notify();
                }
                true
            }
            AiStreamMsg::Delta(delta) => {
                active.streaming_tool_name = None;
                active.streaming_tool_bytes = 0;
                active.round_partial.push_str(&delta);
                active.partial.push_str(&delta);
                if visible {
                    self.ai_panel.sync_transcript(&visible_conv, slack);
                    let _ = self.ai_panel.new_content();
                    cx.notify();
                }
                true
            }
            AiStreamMsg::ToolCallDelta { name, bytes } => {
                if let Some(tool_name) = name.filter(|s| !s.trim().is_empty()) {
                    active.streaming_tool_name = Some(tool_name);
                    active.streaming_tool_bytes = bytes;
                } else {
                    active.streaming_tool_bytes = active.streaming_tool_bytes.saturating_add(bytes);
                }
                if visible {
                    cx.notify();
                }
                true
            }
            AiStreamMsg::Finished(result) => match result {
                Ok(response) => {
                    if let Some(usage) = response.usage {
                        active.add_usage(usage);
                    }
                    if let Some(reason) = response.finish_reason.clone() {
                        active.last_finish_reason = Some(reason);
                    }
                    if let Some(model) = response
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                    {
                        active.model_name = model.to_owned();
                    }
                    // Capture any non-streaming fallback thinking/content not emitted via deltas.
                    if active.round_partial.is_empty() && !response.content.is_empty() {
                        active.round_partial = response.content.clone();
                        if !active.partial.is_empty() && !active.partial.ends_with('\n') {
                            active.partial.push_str("\n\n");
                        }
                        active.partial.push_str(&response.content);
                    }
                    if active.thinking.is_empty() && !response.thinking.is_empty() {
                        active.thinking = response.thinking.clone();
                    }
                    let round_text = if response.content.is_empty() {
                        active.round_partial.clone()
                    } else {
                        response.content.clone()
                    };

                    if active.assistant_mode && !response.tool_calls.is_empty() {
                        if active.step_count >= AI_MAX_TOOL_STEPS {
                            let strings = copy::ai_for(self.workspace.locale());
                            let notice = copy::fill(
                                strings.tool_step_limit,
                                &[("max", &AI_MAX_TOOL_STEPS.to_string())],
                            );
                            if !active.partial.is_empty() {
                                active.partial.push_str("\n\n");
                            }
                            active.partial.push_str(&notice);
                            self.ai_finalize_stream(conv_id, false, cx);
                            return false;
                        }
                        active.streaming_tool_name = None;
                        active.streaming_tool_bytes = 0;
                        let round_thinking =
                            (!response.thinking.is_empty()).then(|| response.thinking.clone());
                        active.wire_messages.push(
                            ChatMessage::assistant_with_tool_calls(
                                round_text,
                                response.tool_calls.clone(),
                            )
                            .with_thinking_signature(
                                round_thinking,
                                response.thinking_signature.clone(),
                            ),
                        );
                        if !active.partial.is_empty() && !active.partial.ends_with('\n') {
                            active.partial.push_str("\n\n");
                        }
                        active.record_plan_calls(&response.tool_calls);
                        for call in response.tool_calls {
                            active.pending_calls.push_back(call);
                        }
                        let conv_owned = conv_id.to_owned();
                        self.ai_process_next_tool_call(&conv_owned, cx);
                        return false;
                    }

                    self.ai_finalize_stream(conv_id, false, cx);
                    false
                }
                Err(AiError::Cancelled) => {
                    self.ai_panel.mark_unfinished(conv_id, None, false);
                    self.ai_finalize_stream(conv_id, true, cx);
                    false
                }
                Err(error) => {
                    let is_assistant = active.assistant_mode;
                    let unsupported_tools =
                        is_assistant && ai_error_looks_like_unsupported_tools(&error);
                    // The notice opens with the kind's own short reason (the wait a
                    // rate limit asked for among them); the error itself, already
                    // redacted by the client, is the detail it unfolds to (R9).
                    let failure = (error.to_string(), AiFailureKind::of(&error));
                    self.ai_panel
                        .mark_unfinished(conv_id, Some(failure), unsupported_tools);
                    self.ai_finalize_stream(conv_id, true, cx);
                    false
                }
            },
        }
    }

    /// Completes and removes the active stream for `conv_id`, persisting the reply
    /// with per-reply model attribution, finish_reason, usage, redacted tool records,
    /// and stable message-ID keyed thinking disclosure (R2, R3, R4).
    fn ai_finalize_stream(&mut self, conv_id: &str, cancelled: bool, cx: &mut Context<Self>) {
        let Some(finished) = self.ai_panel.streams.remove(conv_id) else {
            return;
        };
        let visible = finished.conversation_id == self.ai_conversation_id();
        let has_payload = !finished.partial.trim().is_empty() || !finished.tool_records.is_empty();
        if has_payload {
            let mut msg = AiHistoryMessage::assistant(finished.partial, now_unix(), cancelled)
                .with_model(finished.model_name.clone())
                .with_tool_records(finished.tool_records);
            if let Some(reason) = finished.last_finish_reason {
                msg = msg.with_finish_reason(reason.as_str());
            }
            if let Some(usage) = finished.accumulated_usage {
                msg = msg.with_usage(AiStoredUsage {
                    input_units: usage.input_tokens,
                    output_units: usage.output_tokens,
                    total_units: usage.total_tokens,
                });
            }
            if !finished.thinking.trim().is_empty() {
                msg = msg.with_thinking(finished.thinking.clone());
            }
            if let Some(plan) = finished.plan.filter(|p| p.steps.len() >= 2) {
                msg = msg.with_plan(plan);
            }
            self.ai_history.push_message_in_scope(
                finished.conversation_id.clone(),
                Some(finished.scope),
                None, // Keep the conversation binding chosen during the stream.
                msg,
            );
            if !finished.thinking.trim().is_empty()
                && let Some(msg_id) =
                    self.ai_history
                        .get(&finished.conversation_id)
                        .and_then(|conv| {
                            let idx = conv.messages.len().checked_sub(1)?;
                            conv.message_id_at(idx)
                        })
            {
                self.ai_panel.turn_thinking.insert(
                    (finished.conversation_id.clone(), msg_id),
                    finished.thinking,
                );
            }
        }
        if visible {
            let slack = self.metrics().scale(AI_FOLLOW_SLACK);
            let conversation = self.ai_conversation_id();
            self.ai_panel.sync_transcript(&conversation, slack);
            let _ = self.ai_panel.new_content();
        }
        if !cancelled && !self.ai_compact_busy.contains(conv_id) {
            let budget = self.ai_context_budget_for(conv_id, cx);
            if budget.percent >= AI_AUTO_COMPACT_TRIGGER_PCT
                && let Some(conv) = self.ai_history.get(conv_id)
                && ai_compact_split_index(&conv.messages).is_some()
                && self.ai_auto_compact_attempted.get(conv_id).copied() != Some(conv.messages.len())
            {
                self.ai_auto_compact_attempted
                    .insert(conv_id.to_owned(), conv.messages.len());
                self.ai_summarize_and_compact(conv_id.to_owned(), cx);
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Built-in Troubleshooting Assistant Internal Tool Loop (R3, R11)
    // -----------------------------------------------------------------------

    /// Pops and dispatches the next pending tool call (or contiguous multi-file
    /// `sftp_write_file` review batch) for `conv_id`, or launches the next LLM
    /// streaming round once all tool calls in this step have finished (R3, R6, R7).
    fn ai_process_next_tool_call(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        // If the user cancelled remaining steps while an earlier step was running,
        // skip everything unexecuted and finalize the turn preserving completed results (R6).
        let cancel_requested = self
            .ai_panel
            .streams
            .get(conv_id)
            .is_some_and(|s| s.cancel_remaining_requested);
        if cancel_requested {
            self.ai_drain_remaining_as_skipped(conv_id);
            self.ai_finalize_stream(conv_id, false, cx);
            return;
        }

        // Check for >=2 contiguous `sftp_write_file` calls to group into a unified
        // Multi-File Diff Review batch (R6).
        if self.ai_try_start_multi_file_diff_batch(conv_id, cx) {
            return;
        }

        let next_call = {
            let Some(stream) = self.ai_panel.streams.get_mut(conv_id) else {
                return;
            };
            stream.pending_calls.pop_front()
        };

        let Some(call) = next_call else {
            // All tool calls in this round finished -> launch the next model round.
            if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                stream.step_count = stream.step_count.saturating_add(1);
            }
            self.ai_launch_stream_round(conv_id.to_owned(), cx);
            cx.notify();
            return;
        };

        if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            stream.set_plan_step_status(&call.id, AiPlanStepStatus::Running, None);
        }

        let args = match call.parsed_arguments() {
            Ok(val) => val,
            Err(err) => {
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "error",
                    None,
                    format!("Invalid JSON tool arguments: {err}"),
                    false,
                    true,
                    0,
                    cx,
                );
                return;
            }
        };

        // External MCP Client tools (`mcp__<slug>__<tool>`) NEVER fall through to
        // built-in read-only auto-run; they strictly obey `ExternalMcpGrant` (default Ask) (R7).
        if is_external_mcp_tool(&call.name) {
            self.ai_prepare_external_mcp_tool(conv_id, call, args, cx);
            return;
        }

        if ai_tool_is_read_only(&call.name) {
            // Reads run unless the tool policy refuses them or wants each one
            // approved (R4); unmapped reads (hosts, notes, monitor, SFTP reads) always run.
            match self.tool_policy().decide(&call.name, None, false) {
                PolicyDecision::Run => self.ai_execute_read_only_tool(conv_id, call, args, cx),
                PolicyDecision::Deny(reason) => {
                    let input_summary = self.ai_redacted_summary(&call.arguments);
                    self.ai_refuse_by_policy(conv_id, call, None, input_summary, &reason, cx);
                }
                PolicyDecision::Ask => self.ai_prepare_read_approval(conv_id, call, args, cx),
            }
        } else {
            self.ai_prepare_approval_tool(conv_id, call, args, cx);
        }
    }

    /// Cancels all unexecuted remaining steps in the active multi-step execution plan,
    /// marking them `Skipped` while preserving every completed step & result (R6).
    pub(crate) fn ai_cancel_remaining_plan(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        let mut had_pending_ui = false;
        if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            stream.cancel_remaining_requested = true;
            if let Some(pending) = stream.current_approval.take() {
                had_pending_ui = true;
                stream.set_plan_step_status(
                    &pending.call.id,
                    AiPlanStepStatus::Skipped,
                    Some("Cancelled remaining steps".to_owned()),
                );
                let target = Some(ai_pending_target_label(&pending.operation));
                stream.tool_records.push(AiStoredToolRecord {
                    tool_name: pending.call.name.clone(),
                    target,
                    status: "skipped".to_owned(),
                    input_summary: None,
                    result_summary: Some(
                        "Cancelled by user (remaining plan steps skipped).".to_owned(),
                    ),
                    redacted: false,
                    duration_ms: Some(0),
                });
                stream.wire_messages.push(ChatMessage::tool_result(
                    pending.call.id,
                    Some(pending.call.name),
                    "Skipped: user cancelled remaining execution plan steps.".to_owned(),
                    true,
                ));
            }
            if let Some(batch) = stream.current_multi_file_approval.take() {
                had_pending_ui = true;
                for item in batch.items {
                    stream.set_plan_step_status(
                        &item.call.id,
                        AiPlanStepStatus::Skipped,
                        Some("Cancelled remaining steps".to_owned()),
                    );
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: item.call.name.clone(),
                        target: Some(ai_operation_target_label(&item.operation)),
                        status: "skipped".to_owned(),
                        input_summary: None,
                        result_summary: Some(
                            "Cancelled by user (remaining plan steps skipped).".to_owned(),
                        ),
                        redacted: false,
                        duration_ms: Some(0),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        item.call.id,
                        Some(item.call.name),
                        "Skipped: user cancelled remaining execution plan steps.".to_owned(),
                        true,
                    ));
                }
            }
        }
        self.ai_drain_remaining_as_skipped(conv_id);
        let running = self
            .ai_panel
            .streams
            .get(conv_id)
            .and_then(|s| s.running_tool.as_ref())
            .is_some();
        if had_pending_ui || !running {
            self.ai_finalize_stream(conv_id, false, cx);
        } else {
            cx.notify();
        }
    }

    fn ai_drain_remaining_as_skipped(&mut self, conv_id: &str) {
        let Some(stream) = self.ai_panel.streams.get_mut(conv_id) else {
            return;
        };
        let skipped_calls = stream.cancel_remaining_plan_steps();
        for call in skipped_calls {
            stream.tool_records.push(AiStoredToolRecord {
                tool_name: call.name.clone(),
                target: None,
                status: "skipped".to_owned(),
                input_summary: None,
                result_summary: Some("Skipped because remaining steps were cancelled.".to_owned()),
                redacted: false,
                duration_ms: Some(0),
            });
            stream.wire_messages.push(ChatMessage::tool_result(
                call.id,
                Some(call.name),
                "Skipped: user cancelled remaining execution plan steps.".to_owned(),
                true,
            ));
        }
    }

    /// Evaluates policy and dispatches an External MCP Client tool (`mcp__<slug>__<tool>`) (R7).
    ///
    /// Security invariant: defaults strictly to [`ExternalMcpGrant::Ask`]; NEVER falls
    /// through to `PolicyDecision::Run`; records redacted audit events in `mcp_audit.json`.
    fn ai_prepare_external_mcp_tool(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        args: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let input_summary = self.ai_redacted_summary(&call.arguments);
        let Some(route) = self.ext_mcp.resolve_tool_route(&call.name) else {
            self.ai_finish_tool_call(
                conv_id,
                call,
                None,
                "error",
                input_summary,
                "External MCP server is disabled, disconnected, or tool is no longer available."
                    .to_owned(),
                false,
                true,
                0,
                cx,
            );
            return;
        };
        let session_disabled = self.ai_ext_mcp_session_disabled.contains(conv_id);
        let server_muted = self
            .ai_ext_mcp_muted_servers
            .get(conv_id)
            .is_some_and(|set| set.contains(&route.server_id));
        if session_disabled || server_muted {
            let high_risk = crate::app::mcp_client::external_tool_is_high_risk(&route.tool, &args);
            let message = if session_disabled {
                format!(
                    "External MCP tools are disabled for this conversation (blocked '{}' on '{}').",
                    route.raw_tool_name, route.server_name
                )
            } else {
                format!(
                    "External MCP server '{}' is muted for this conversation (blocked '{}').",
                    route.server_name, route.raw_tool_name
                )
            };
            self.ai_record_external_mcp_audit(
                &route.server_name,
                &call.name,
                &route.raw_tool_name,
                McpAuditOutcome::Denied,
                0,
                Some(&message),
                high_risk,
                cx,
            );
            self.ai_finish_tool_call(
                conv_id,
                call,
                Some(route.server_name),
                AI_TOOL_STATUS_POLICY_DENIED,
                input_summary,
                message,
                false,
                true,
                0,
                cx,
            );
            return;
        }
        let Some(server) = self.ext_mcp.library.get(route.server_id).cloned() else {
            self.ai_finish_tool_call(
                conv_id,
                call,
                Some(route.server_name),
                "error",
                input_summary,
                "External MCP server configuration was removed.".to_owned(),
                false,
                true,
                0,
                cx,
            );
            return;
        };
        let per_tool_override = server
            .tool_overrides
            .iter()
            .find(|o| o.tool_name == route.raw_tool_name)
            .map(|o| o.grant);
        let high_risk = crate::app::mcp_client::external_tool_is_high_risk(&route.tool, &args);
        let decision = self.tool_policy().decide_external_mcp(
            Some(server.default_grant),
            per_tool_override,
            high_risk,
        );
        let redacted_args = crate::app::mcp_client::redact_external_mcp_args(
            &serde_json::to_string_pretty(&args).unwrap_or_else(|_| call.arguments.clone()),
        );

        match decision {
            ExternalMcpDecision::Deny => {
                let message = format!(
                    "Refused by external MCP policy for server '{}' tool '{}'.",
                    route.server_name, route.raw_tool_name
                );
                self.ai_record_external_mcp_audit(
                    &route.server_name,
                    &call.name,
                    &route.raw_tool_name,
                    McpAuditOutcome::Denied,
                    0,
                    Some(&message),
                    high_risk,
                    cx,
                );
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    Some(route.server_name),
                    AI_TOOL_STATUS_POLICY_DENIED,
                    input_summary,
                    message,
                    false,
                    true,
                    0,
                    cx,
                );
            }
            ExternalMcpDecision::Run => {
                self.ai_execute_external_mcp_tool(
                    conv_id,
                    call,
                    route.server_id,
                    route.server_name,
                    route.raw_tool_name,
                    args,
                    McpAuditOutcome::PolicyApproved,
                    high_risk,
                    Instant::now(),
                    cx,
                );
            }
            ExternalMcpDecision::Ask => {
                if !high_risk
                    && self
                        .ai_panel
                        .is_tool_allowed_in_session(conv_id, &call.name)
                {
                    self.ai_execute_external_mcp_tool(
                        conv_id,
                        call,
                        route.server_id,
                        route.server_name,
                        route.raw_tool_name,
                        args,
                        McpAuditOutcome::Approved,
                        high_risk,
                        Instant::now(),
                        cx,
                    );
                    return;
                }
                let risk = if high_risk {
                    ApprovalRiskAssessment {
                        level: ApprovalRiskLevel::High,
                        reasons: vec![shellune_mcp::ApprovalRiskReason::DestructiveFilesystem],
                    }
                } else {
                    ai_read_approval_risk()
                };
                let op = AiPendingOperation::ExternalMcp {
                    server_id: route.server_id,
                    server_name: route.server_name,
                    transport_label: route.transport_label.to_owned(),
                    namespaced_name: route.namespaced_name,
                    raw_tool_name: route.raw_tool_name,
                    args,
                    redacted_args,
                };
                self.ai_present_approval(
                    conv_id,
                    call,
                    op,
                    ApprovalContext::default(),
                    risk,
                    None,
                    None,
                    None,
                    cx,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ai_execute_external_mcp_tool(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        server_id: ExternalMcpServerId,
        server_name: String,
        raw_tool_name: String,
        args: serde_json::Value,
        ok_outcome: McpAuditOutcome,
        high_risk: bool,
        started: Instant,
        cx: &mut Context<Self>,
    ) {
        let input_summary = self.ai_redacted_summary(&call.arguments);
        let rx = self.ext_mcp_call_tool(server_id, raw_tool_name.clone(), args, cx);
        let expected_request_id = self.ai_panel.streams.get_mut(conv_id).map(|stream| {
            stream.running_tool = Some(call.name.clone());
            stream.set_plan_step_status(&call.id, AiPlanStepStatus::Running, None);
            stream.request_id
        });
        let Some(expected_request_id) = expected_request_id else {
            return;
        };
        let conv_owned = conv_id.to_owned();
        let target = Some(format!("{server_name} · {raw_tool_name}"));
        cx.spawn(async move |view, cx| {
            let res = rx.await;
            let _ = view.update(cx, |this, cx| {
                if this.ai_panel.streams.get(&conv_owned).map(|s| s.request_id)
                    != Some(expected_request_id)
                {
                    return;
                }
                let dur = started.elapsed().as_millis() as u64;
                match res {
                    Ok(Ok(tool_res)) => {
                        let status = if tool_res.is_error { "error" } else { "ok" };
                        let outcome = if tool_res.is_error {
                            McpAuditOutcome::Failed
                        } else {
                            ok_outcome
                        };
                        let err_summary = tool_res.is_error.then_some(tool_res.text.as_str());
                        this.ai_record_external_mcp_audit(
                            &server_name,
                            &call.name,
                            &raw_tool_name,
                            outcome,
                            dur,
                            err_summary,
                            high_risk,
                            cx,
                        );
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            status,
                            input_summary,
                            tool_res.text,
                            false,
                            tool_res.is_error,
                            dur,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        let err_text = err.to_string();
                        this.ai_record_external_mcp_audit(
                            &server_name,
                            &call.name,
                            &raw_tool_name,
                            McpAuditOutcome::Failed,
                            dur,
                            Some(&err_text),
                            high_risk,
                            cx,
                        );
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            "error",
                            input_summary,
                            err_text,
                            false,
                            true,
                            dur,
                            cx,
                        );
                    }
                    Err(_) => {
                        let err_text = "External MCP tool call was cancelled";
                        this.ai_record_external_mcp_audit(
                            &server_name,
                            &call.name,
                            &raw_tool_name,
                            McpAuditOutcome::Cancelled,
                            dur,
                            Some(err_text),
                            high_risk,
                            cx,
                        );
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            "error",
                            input_summary,
                            err_text.to_owned(),
                            false,
                            true,
                            dur,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn ai_record_external_mcp_audit(
        &mut self,
        server_name: &str,
        namespaced_tool: &str,
        raw_tool_name: &str,
        outcome: McpAuditOutcome,
        duration_ms: u64,
        error_summary: Option<&str>,
        high_risk: bool,
        cx: &mut Context<Self>,
    ) {
        let token = self.mcp.token();
        let target_raw = format!("External MCP: {server_name} · {raw_tool_name}");
        let target_summary = redact_sensitive_text_with_secret(&target_raw, token.as_ref()).text;
        let redacted_error = error_summary.map(|raw| {
            truncate_tool_summary(&redact_sensitive_text_with_secret(raw, token.as_ref()).text)
        });
        let event = McpAuditEvent {
            id: uuid::Uuid::new_v4(),
            timestamp_unix: now_unix(),
            caller: format!("ai-assistant -> {server_name}"),
            tool_name: namespaced_tool.to_owned(),
            target_summary: Some(target_summary),
            outcome,
            duration_ms,
            error_summary: redacted_error,
            high_risk,
        };
        self.mcp_record_external_audit(event, cx);
    }

    /// Answers a tool call the tool policy refuses: the reason goes back to the model
    /// as the tool result and shows on the call's card in the transcript (R4).
    fn ai_refuse_by_policy(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        target: Option<String>,
        input_summary: Option<String>,
        reason: &DenyReason,
        cx: &mut Context<Self>,
    ) {
        let message = format!(
            "Refused by the Shellune tool policy: {reason}. The user decides this in Settings; do not retry the same call."
        );
        self.ai_finish_tool_call(
            conv_id,
            call,
            target,
            AI_TOOL_STATUS_POLICY_DENIED,
            input_summary,
            message,
            false,
            true,
            0,
            cx,
        );
    }

    /// Pauses a terminal read for approval because the user set reading terminal
    /// content to ask (R4). A read the user allowed for this chat runs at once.
    fn ai_prepare_read_approval(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        args: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        if self
            .ai_panel
            .is_tool_allowed_in_session(conv_id, &call.name)
        {
            self.ai_execute_read_only_tool(conv_id, call, args, cx);
            return;
        }
        let input_summary = self.ai_redacted_summary(&call.arguments);
        let preflight = self.ai_resolve_tool_session_id(&args).and_then(|sid| {
            self.internal_tool_preflight_terminal(&sid, cx)
                .map(|preflight| (sid, preflight.label))
                .map_err(|error| error.to_string())
        });
        let (session_id, session_label) = match preflight {
            Ok(found) => found,
            Err(err) => {
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "error",
                    input_summary,
                    err,
                    false,
                    true,
                    0,
                    cx,
                );
                return;
            }
        };
        let operation = AiPendingOperation::Read {
            tool_name: call.name.clone(),
            session_id,
            session_label,
            args,
        };
        self.ai_present_approval(
            conv_id,
            call,
            operation,
            ApprovalContext::default(),
            ai_read_approval_risk(),
            None,
            None,
            None,
            cx,
        );
    }

    /// Resolves `session_id` argument or defaults to the active session when omitted.
    fn ai_resolve_tool_session_id(&self, args: &serde_json::Value) -> Result<String, String> {
        if let Some(sid) = args
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(sid.to_owned());
        }
        self.active.map(|id| id.to_string()).ok_or_else(|| {
            "session_id is required when no active terminal session is open".to_owned()
        })
    }

    /// Executes one read-only internal tool automatically with secret redaction (R3, R8, R11).
    fn ai_execute_read_only_tool(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        args: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let started = Instant::now();
        let input_summary = self.ai_redacted_summary(&call.arguments);

        match call.name.as_str() {
            "list_hosts" => {
                let query = json_opt_str(&args, "query");
                let group = json_opt_str(&args, "group");
                let hosts = self.internal_tool_list_hosts(query, group);
                let json = serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".to_owned());
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "ok",
                    input_summary,
                    json,
                    false,
                    false,
                    started.elapsed().as_millis() as u64,
                    cx,
                );
            }
            "list_sessions" => {
                let sessions = self.internal_tool_list_sessions(cx);
                let json = serde_json::to_string(&sessions).unwrap_or_else(|_| "[]".to_owned());
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "ok",
                    input_summary,
                    json,
                    false,
                    false,
                    started.elapsed().as_millis() as u64,
                    cx,
                );
            }
            "read_terminal_output" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let max_lines =
                    json_opt_usize(&args, "max_lines").unwrap_or(DEFAULT_READ_MAX_LINES);
                let max_bytes =
                    json_opt_usize(&args, "max_bytes").unwrap_or(DEFAULT_READ_MAX_BYTES);
                match self.internal_tool_read_terminal_output(&sid, max_lines, max_bytes, cx) {
                    Ok(resp) => {
                        let redacted = resp.redacted;
                        let json = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(sid),
                            "ok",
                            input_summary,
                            json,
                            redacted,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(sid),
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            "read_command_blocks" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let limit = json_opt_usize(&args, "limit").unwrap_or(DEFAULT_COMMAND_BLOCKS_LIMIT);
                let max_bytes = json_opt_usize(&args, "max_output_bytes")
                    .unwrap_or(shellune_mcp::DEFAULT_BLOCK_MAX_OUTPUT_BYTES);
                match self.internal_tool_read_command_blocks(&sid, limit, max_bytes, cx) {
                    Ok(resp) => {
                        let redacted = resp.redacted;
                        let json = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(sid),
                            "ok",
                            input_summary,
                            json,
                            redacted,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(sid),
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            "search_notes" => {
                let scope_filter =
                    json_opt_str(&args, "scope").and_then(|raw| parse_ai_note_scope(&raw).ok());
                let query = SearchNotesQuery {
                    query: json_opt_str(&args, "query").unwrap_or_default(),
                    tag: json_opt_str(&args, "tag"),
                    scope_filter,
                    limit: json_opt_usize(&args, "limit").unwrap_or(DEFAULT_SEARCH_NOTES_LIMIT),
                };
                match self.internal_tool_search_notes(query) {
                    Ok(resp) => {
                        let json = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "ok",
                            input_summary,
                            json,
                            false,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            "get_note" => {
                let note_id = json_opt_str(&args, "note_id").unwrap_or_default();
                match self.internal_tool_get_note(&note_id) {
                    Ok(resp) => {
                        let target = Some(resp.title.clone());
                        let json = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            target,
                            "ok",
                            input_summary,
                            json,
                            false,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(note_id),
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            "list_snippets" => {
                let query = json_opt_str(&args, "query");
                let tag = json_opt_str(&args, "tag");
                let folder = json_opt_str(&args, "folder");
                let limit = json_opt_usize(&args, "limit").unwrap_or(DEFAULT_LIST_SNIPPETS_LIMIT);
                match self.internal_tool_list_snippets(query, tag, folder, limit) {
                    Ok(resp) => {
                        let json = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "ok",
                            input_summary,
                            json,
                            false,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            "sftp_list_dir" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let path = json_opt_str(&args, "path").unwrap_or_else(|| ".".to_owned());
                let limit = json_opt_usize(&args, "limit").unwrap_or(DEFAULT_SFTP_LIST_LIMIT);
                let rx = self.internal_tool_sftp_list_dir(&sid, path.clone(), limit, cx);
                let target = Some(format!("{sid}:{path}"));
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            "sftp_read_file" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let path = match json_opt_str(&args, "path") {
                    Some(p) => p,
                    None => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            Some(sid),
                            "error",
                            input_summary,
                            "missing required argument: path".to_owned(),
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let max_bytes =
                    json_opt_usize(&args, "max_bytes").unwrap_or(DEFAULT_SFTP_READ_MAX_BYTES);
                let rx = self.internal_tool_sftp_read_file(&sid, path.clone(), max_bytes, cx);
                let target = Some(format!("{sid}:{path}"));
                let expected_request_id = self.ai_panel.streams.get_mut(conv_id).map(|stream| {
                    stream.running_tool = Some(call.name.clone());
                    stream.request_id
                });
                let Some(expected_request_id) = expected_request_id else {
                    return;
                };
                let conv_owned = conv_id.to_owned();
                cx.spawn(async move |view, cx| {
                    let res = rx.await;
                    let _ = view.update(cx, |this, cx| {
                        if this.ai_panel.streams.get(&conv_owned).map(|s| s.request_id)
                            != Some(expected_request_id)
                        {
                            return;
                        }
                        let dur = started.elapsed().as_millis() as u64;
                        match res {
                            Ok(Ok(resp)) => {
                                let redacted = resp.redacted;
                                let json = serde_json::to_string(&resp)
                                    .unwrap_or_else(|_| "{}".to_owned());
                                this.ai_finish_tool_call(
                                    &conv_owned,
                                    call,
                                    target,
                                    "ok",
                                    input_summary,
                                    json,
                                    redacted,
                                    false,
                                    dur,
                                    cx,
                                );
                            }
                            Ok(Err(err)) => {
                                this.ai_finish_tool_call(
                                    &conv_owned,
                                    call,
                                    target,
                                    "error",
                                    input_summary,
                                    err.to_string(),
                                    false,
                                    true,
                                    dur,
                                    cx,
                                );
                            }
                            Err(_) => {
                                this.ai_finish_tool_call(
                                    &conv_owned,
                                    call,
                                    target,
                                    "error",
                                    input_summary,
                                    "SFTP read cancelled".to_owned(),
                                    false,
                                    true,
                                    dur,
                                    cx,
                                );
                            }
                        }
                    });
                })
                .detach();
                cx.notify();
            }
            "read_monitor_metrics" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let include_per_core = args
                    .get("include_per_core")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let include_disk_io = args
                    .get("include_disk_io")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let rx = self.internal_tool_read_monitor_metrics(
                    &sid,
                    include_per_core,
                    include_disk_io,
                    cx,
                );
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    Some(sid),
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            "list_monitor_processes" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let query = json_opt_str(&args, "query");
                let sort_by = match json_opt_str(&args, "sort_by").as_deref() {
                    Some("memory") => McpMonitorProcessSort::Memory,
                    Some("pid") => McpMonitorProcessSort::Pid,
                    Some("name") => McpMonitorProcessSort::Name,
                    _ => McpMonitorProcessSort::Cpu,
                };
                let limit =
                    json_opt_usize(&args, "limit").unwrap_or(DEFAULT_MONITOR_PROCESSES_LIMIT);
                let rx = self.internal_tool_list_monitor_processes(&sid, query, sort_by, limit, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    Some(sid),
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            "list_monitor_runtime" => {
                let sid = match self.ai_resolve_tool_session_id(&args) {
                    Ok(sid) => sid,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            None,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                let query = McpMonitorRuntimeQuery {
                    include_containers: args
                        .get("include_containers")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true),
                    include_ports: args
                        .get("include_ports")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true),
                    include_services: args
                        .get("include_services")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true),
                    query: json_opt_str(&args, "query"),
                    limit: json_opt_usize(&args, "limit").unwrap_or(DEFAULT_MONITOR_RUNTIME_LIMIT),
                };
                let rx = self.internal_tool_list_monitor_runtime(&sid, query, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    Some(sid),
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            other => {
                let err_msg = format!("Unknown internal tool: {other}");
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "error",
                    input_summary,
                    err_msg,
                    false,
                    true,
                    0,
                    cx,
                );
            }
        }
    }

    /// Awaits a `oneshot::Receiver<Result<T, McpBackendError>>` for an async internal tool.
    #[allow(clippy::too_many_arguments)]
    fn ai_await_async_tool<T: Send + 'static>(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        target: Option<String>,
        input_summary: Option<String>,
        started: Instant,
        rx: oneshot::Receiver<Result<T, shellune_mcp::McpBackendError>>,
        encode: impl FnOnce(T) -> (String, &'static str) + 'static,
        cx: &mut Context<Self>,
    ) {
        let expected_request_id = self.ai_panel.streams.get_mut(conv_id).map(|stream| {
            stream.running_tool = Some(call.name.clone());
            stream.request_id
        });
        let Some(expected_request_id) = expected_request_id else {
            return;
        };
        let conv_owned = conv_id.to_owned();
        cx.spawn(async move |view, cx| {
            let res = rx.await;
            let _ = view.update(cx, |this, cx| {
                if this.ai_panel.streams.get(&conv_owned).map(|s| s.request_id)
                    != Some(expected_request_id)
                {
                    return;
                }
                let dur = started.elapsed().as_millis() as u64;
                match res {
                    Ok(Ok(val)) => {
                        let (raw_json, status) = encode(val);
                        let token = this.mcp.token();
                        let scrubbed = redact_sensitive_text_with_secret(&raw_json, token.as_ref());
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            status,
                            input_summary,
                            scrubbed.text,
                            scrubbed.redacted,
                            status == "error",
                            dur,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            dur,
                            cx,
                        );
                    }
                    Err(_) => {
                        this.ai_finish_tool_call(
                            &conv_owned,
                            call,
                            target,
                            "error",
                            input_summary,
                            "Tool operation was cancelled".to_owned(),
                            false,
                            true,
                            dur,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Preflights a write/exec/SFTP/connect tool call, evaluates unified risk + alternate-screen
    /// TUI status, auto-executes ONLY when non-high-risk AND granted in `session_allowed_tools`,
    /// otherwise pauses for inline human approval (R3, R8, R11).
    fn ai_prepare_approval_tool(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        args: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let input_summary = self.ai_redacted_summary(&call.arguments);
        let built = self.ai_build_approval_operation(&call.name, &args, cx);
        let (operation, approval_ctx, execute_options) = match built {
            Ok(tuple) => tuple,
            Err(err) => {
                self.ai_finish_tool_call(
                    conv_id,
                    call,
                    None,
                    "error",
                    input_summary,
                    err,
                    false,
                    true,
                    0,
                    cx,
                );
                return;
            }
        };

        if let Err(reason) = operation.validate_terminal_input() {
            self.ai_finish_tool_call(
                conv_id,
                call,
                Some(ai_operation_target_label(&operation)),
                "error",
                input_summary,
                reason,
                false,
                true,
                0,
                cx,
            );
            return;
        }
        let risk = assess_approval_risk_with_context(&operation, approval_ctx);
        let requires_explicit = ai_approval_requires_explicit_gate(&risk);
        let tool_category = operation.tool_name().to_owned();

        // The tool policy decides first: a refused call never reaches a card, and a
        // call it allows runs; high risk always comes back as Ask (R4).
        match self.tool_policy().decide(
            &tool_category,
            operation.terminal_input(),
            requires_explicit,
        ) {
            PolicyDecision::Deny(reason) => {
                let target = Some(ai_operation_target_label(&operation));
                self.ai_refuse_by_policy(conv_id, call, target, input_summary, &reason, cx);
                return;
            }
            PolicyDecision::Run => {
                self.ai_execute_approved_operation(
                    conv_id,
                    call,
                    operation,
                    execute_options,
                    Instant::now(),
                    cx,
                );
                return;
            }
            PolicyDecision::Ask => {}
        }

        // Non-high-risk tools allowed in this chat session execute immediately;
        // High-risk and alternate-screen TUI commands ALWAYS require explicit approval (R3, R11).
        if !requires_explicit
            && self
                .ai_panel
                .is_tool_allowed_in_session(conv_id, &tool_category)
        {
            self.ai_execute_approved_operation(
                conv_id,
                call,
                operation,
                execute_options,
                Instant::now(),
                cx,
            );
            return;
        }

        // For SFTP writes, fetch the current remote file (bounded to 256 KiB) to
        // compute a structured line-level diff preview before displaying the card (R7).
        if let ApprovalOperation::SftpWriteFile {
            session_id,
            remote_path,
            content,
            ..
        } = &operation
        {
            let Some(request_id) = self.ai_panel.streams.get(conv_id).map(|s| s.request_id) else {
                return;
            };
            if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                stream.running_tool = Some(call.name.clone());
            }
            let rx = self.internal_tool_sftp_read_file_for_diff(
                session_id,
                remote_path.clone(),
                DEFAULT_SFTP_READ_MAX_BYTES,
                cx,
            );
            let proposed = content.clone();
            self.ai_spawn_single_sftp_preflight(
                conv_id.to_owned(),
                request_id,
                call,
                operation,
                approval_ctx,
                risk,
                execute_options,
                proposed,
                rx,
                cx,
            );
            return;
        }

        self.ai_present_write_approval(
            conv_id,
            call,
            operation,
            approval_ctx,
            risk,
            execute_options,
            None,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn ai_spawn_single_sftp_preflight(
        &mut self,
        conv_owned: String,
        request_id: u64,
        call: AiToolCall,
        operation: ApprovalOperation,
        approval_ctx: ApprovalContext,
        risk: ApprovalRiskAssessment,
        execute_options: Option<ExecuteCommandOptions>,
        proposed: String,
        rx: oneshot::Receiver<
            Result<shellune_mcp::McpSftpReadFileResult, shellune_mcp::McpBackendError>,
        >,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |view, cx| {
            let read_res = rx.await;
            let _ = view.update(cx, |this, cx| {
                let Some((same_request, cancelled, cancel_remaining)) =
                    this.ai_panel.streams.get(&conv_owned).map(|s| {
                        (
                            s.request_id == request_id,
                            s.cancel.load(std::sync::atomic::Ordering::Acquire),
                            s.cancel_remaining_requested,
                        )
                    })
                else {
                    return;
                };
                if !same_request || cancelled {
                    return;
                }
                if let Some(stream) = this.ai_panel.streams.get_mut(&conv_owned) {
                    stream.running_tool = None;
                }
                if cancel_remaining {
                    if let Some(stream) = this.ai_panel.streams.get_mut(&conv_owned) {
                        stream.set_plan_step_status(
                            &call.id,
                            AiPlanStepStatus::Skipped,
                            Some("Cancelled remaining steps".to_owned()),
                        );
                        stream.tool_records.push(AiStoredToolRecord {
                            tool_name: call.name.clone(),
                            target: Some(ai_operation_target_label(&operation)),
                            status: "skipped".to_owned(),
                            input_summary: None,
                            result_summary: Some(
                                "Skipped because remaining steps were cancelled.".to_owned(),
                            ),
                            redacted: false,
                            duration_ms: Some(0),
                        });
                        stream.wire_messages.push(ChatMessage::tool_result(
                            call.id,
                            Some(call.name),
                            "Skipped: user cancelled remaining execution plan steps.".to_owned(),
                            true,
                        ));
                    }
                    this.ai_drain_remaining_as_skipped(&conv_owned);
                    this.ai_finalize_stream(&conv_owned, false, cx);
                    return;
                }
                let preview = match read_res {
                    Ok(res) => SftpWritePreview::from_read_result(
                        res,
                        &proposed,
                        DEFAULT_SFTP_READ_MAX_BYTES,
                    ),
                    Err(_) => SftpWritePreview::read_failed("preflight diff read was cancelled"),
                };
                let token = this.mcp.token();
                let preview = super::mcp::redact_sftp_write_preview_error(preview, token.as_ref());
                this.ai_present_write_approval(
                    &conv_owned,
                    call,
                    operation,
                    approval_ctx,
                    risk,
                    execute_options,
                    Some(preview),
                    cx,
                );
            });
        })
        .detach();
        cx.notify();
    }

    /// Constructs the inline payload editor (with live risk + SFTP diff recomputation)
    /// and presents an approval card for a mutating built-in AI tool call (R3, R7).
    #[allow(clippy::too_many_arguments)]
    fn ai_present_write_approval(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        operation: ApprovalOperation,
        approval_ctx: ApprovalContext,
        risk: shellune_mcp::ApprovalRiskAssessment,
        execute_options: Option<ExecuteCommandOptions>,
        sftp_write_preview: Option<SftpWritePreview>,
        cx: &mut Context<Self>,
    ) {
        let editable_text = ai_editable_payload_text(&operation);
        let metrics = self.metrics();
        let conv_for_obs = conv_id.to_owned();
        let payload_editor = editable_text.map(|initial| {
            let area = cx.new(|cx| {
                TextArea::new(initial, metrics.scale(AI_APPROVAL_PAYLOAD_MAX_HEIGHT), cx)
            });
            cx.observe(&area, move |this, area, cx| {
                let updated_text = area.read(cx).text().to_owned();
                if let Some(stream) = this.ai_panel.streams.get_mut(&conv_for_obs)
                    && let Some(pending) = stream.current_approval.as_mut()
                    && pending
                        .payload_editor
                        .as_ref()
                        .is_some_and(|current| current.entity_id() == area.entity_id())
                    && let AiPendingOperation::Write(operation) = &pending.operation
                {
                    if pending
                        .recheck
                        .as_ref()
                        .is_some_and(|text| text != &updated_text)
                    {
                        pending.recheck = None;
                    }
                    let preview_op = ai_apply_edited_payload(operation, &updated_text);
                    pending.risk = assess_approval_risk_with_context(&preview_op, pending.context);
                    if let Some(preview) = pending.sftp_write_preview.as_ref() {
                        pending.sftp_write_diff = Some(preview.recompute(&updated_text));
                    }
                    cx.notify();
                }
            })
            .detach();
            area
        });
        self.ai_present_approval(
            conv_id,
            call,
            AiPendingOperation::Write(operation),
            approval_ctx,
            risk,
            execute_options,
            payload_editor,
            sftp_write_preview,
            cx,
        );
    }

    /// Shows the inline approval card for one tool call (R3, R4, R7).
    #[allow(clippy::too_many_arguments)]
    fn ai_present_approval(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        operation: AiPendingOperation,
        context: ApprovalContext,
        risk: shellune_mcp::ApprovalRiskAssessment,
        execute_options: Option<ExecuteCommandOptions>,
        payload_editor: Option<Entity<TextArea>>,
        sftp_write_preview: Option<SftpWritePreview>,
        cx: &mut Context<Self>,
    ) {
        self.ai_prepare_split_review(conv_id);
        let deny_placeholder =
            copy::ai_for(self.workspace.locale()).approval_deny_reason_placeholder;
        let deny_reason = cx.new(|cx| TextField::new(deny_placeholder, cx));
        let sftp_write_diff = sftp_write_preview
            .as_ref()
            .map(|preview| preview.diff().clone());

        let preflight = operation
            .session_id()
            .and_then(|id| self.internal_tool_preflight_terminal(id, cx).ok());
        let session_tag = preflight.as_ref().and_then(|info| info.session_tag);
        let input_revision = preflight.map(|info| info.input_revision);
        if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            stream.set_plan_step_status(&call.id, AiPlanStepStatus::AwaitingApproval, None);
            stream.current_approval = Some(AiPendingToolApproval {
                input_revision,
                session_tag,
                body_scroll: gpui::ScrollHandle::new(),
                body_focus: cx.focus_handle().tab_stop(false),
                review_focus: cx.focus_handle().tab_stop(false),
                deny_focus: cx.focus_handle().tab_stop(true),
                editing: false,
                options_open: false,
                expanded: false,
                reason_open: false,
                recheck: None,
                call,
                operation,
                context,
                risk,
                sftp_write_preview,
                sftp_write_diff,
                execute_options,
                payload_editor,
                deny_reason,
                started_at: Instant::now(),
            });
        }
        let visible = conv_id == self.ai_conversation_id();
        if visible {
            let slack = self.metrics().scale(AI_FOLLOW_SLACK);
            self.ai_panel.sync_transcript(conv_id, slack);
            let _ = self.ai_panel.new_content();
        }
        cx.notify();
    }

    /// Parses tool arguments and runs preflight checks to construct `(ApprovalOperation,
    /// ApprovalContext, Option<ExecuteCommandOptions>)`.
    fn ai_build_approval_operation(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        cx: &Context<Self>,
    ) -> Result<
        (
            ApprovalOperation,
            ApprovalContext,
            Option<ExecuteCommandOptions>,
        ),
        String,
    > {
        match tool_name {
            "insert_terminal_text" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let text = json_req_str(args, "text")?;
                let preflight = self
                    .internal_tool_preflight_terminal(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::InsertTerminalText {
                        session_id: sid,
                        session_label: preflight.label,
                        text,
                    },
                    ApprovalContext {
                        is_alternate_screen: preflight.is_alternate_screen,
                    },
                    None,
                ))
            }
            "execute_terminal_command" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let command = json_req_str(args, "command")?;
                let wait_for_completion = args
                    .get("wait_for_completion")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let wait_timeout_secs = args
                    .get("wait_timeout_secs")
                    .and_then(serde_json::Value::as_u64);
                let preflight = self
                    .internal_tool_preflight_terminal(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::ExecuteTerminalCommand {
                        session_id: sid,
                        session_label: preflight.label,
                        command,
                    },
                    ApprovalContext {
                        is_alternate_screen: preflight.is_alternate_screen,
                    },
                    Some(ExecuteCommandOptions {
                        wait_for_completion,
                        wait_timeout_secs,
                    }),
                ))
            }
            "create_note" => {
                if !self.notes_enabled {
                    return Err("Runbook Notes module is disabled".to_owned());
                }
                let title = json_req_str(args, "title")?;
                let body = json_req_str(args, "body")?;
                let tags = json_str_vec(args, "tags");
                let scope = json_opt_str(args, "scope").unwrap_or_else(|| "global".to_owned());
                let _ = parse_ai_note_scope(&scope)?;
                Ok((
                    ApprovalOperation::CreateNote {
                        title,
                        tags,
                        scope,
                        body,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "update_note" => {
                if !self.notes_enabled {
                    return Err("Runbook Notes module is disabled".to_owned());
                }
                let note_id = json_req_str(args, "note_id")?;
                let existing = self
                    .internal_tool_get_note(&note_id)
                    .map_err(|e| e.to_string())?;
                let title = json_opt_str(args, "title").unwrap_or_else(|| existing.title.clone());
                let body = json_req_str(args, "body")?;
                let tags = if args.get("tags").is_some() {
                    json_str_vec(args, "tags")
                } else {
                    existing.tags
                };
                Ok((
                    ApprovalOperation::UpdateNote {
                        note_id,
                        note_title: existing.title,
                        title,
                        tags,
                        body,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "append_note" => {
                if !self.notes_enabled {
                    return Err("Runbook Notes module is disabled".to_owned());
                }
                let note_id = json_req_str(args, "note_id")?;
                let addition = json_req_str(args, "addition")?;
                let existing = self
                    .internal_tool_get_note(&note_id)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::AppendNote {
                        note_id,
                        note_title: existing.title,
                        addition,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "connect_host" => {
                let host_id = json_req_str(args, "host_id")?;
                let summary = self
                    .internal_tool_preflight_connect_host(&host_id)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::connect_host(summary),
                    ApprovalContext::default(),
                    None,
                ))
            }
            "sftp_write_file" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let remote_path = json_req_str(args, "path")?;
                let content = json_req_str(args, "content")?;
                let label = self
                    .internal_tool_preflight_sftp(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::SftpWriteFile {
                        session_id: sid,
                        session_label: label,
                        remote_path,
                        content,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "sftp_upload_file" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let local_path = json_req_str(args, "local_path")?;
                let remote_path = json_req_str(args, "remote_path")?;
                let label = self
                    .internal_tool_preflight_sftp(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::SftpUploadFile {
                        session_id: sid,
                        session_label: label,
                        local_path,
                        remote_path,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "sftp_download_file" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let remote_path = json_req_str(args, "remote_path")?;
                let local_path = json_req_str(args, "local_path")?;
                let label = self
                    .internal_tool_preflight_sftp(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::SftpDownloadFile {
                        session_id: sid,
                        session_label: label,
                        remote_path,
                        local_path,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "sftp_delete_path" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let remote_path = json_req_str(args, "path")?;
                let recursive = args
                    .get("recursive")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let label = self
                    .internal_tool_preflight_sftp(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::SftpDeletePath {
                        session_id: sid,
                        session_label: label,
                        remote_path,
                        recursive,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            "sftp_rename_path" => {
                let sid = self.ai_resolve_tool_session_id(args)?;
                let from_path = json_req_str(args, "from_path")?;
                let to_path = json_req_str(args, "to_path")?;
                let label = self
                    .internal_tool_preflight_sftp(&sid, cx)
                    .map_err(|e| e.to_string())?;
                Ok((
                    ApprovalOperation::SftpRenamePath {
                        session_id: sid,
                        session_label: label,
                        from_path,
                        to_path,
                    },
                    ApprovalContext::default(),
                    None,
                ))
            }
            other => Err(format!("Unknown internal tool: {other}")),
        }
    }

    /// Every button is bound to this card's unique entity. A late click for a
    /// previous tool in the same chat must never answer the next request.
    fn ai_pending_card_mut(
        &mut self,
        conv_id: &str,
        id: gpui::EntityId,
    ) -> Option<&mut AiPendingToolApproval> {
        self.ai_panel
            .streams
            .get_mut(conv_id)?
            .current_approval
            .as_mut()
            .filter(|p| p.deny_reason.entity_id() == id)
    }

    fn ai_approve_pending_tool(
        &mut self,
        conv_id: &str,
        id: gpui::EntityId,
        scope: ApprovalScope,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self
            .ai_panel
            .streams
            .get(conv_id)
            .and_then(|s| s.current_approval.as_ref())
            .filter(|p| p.deny_reason.entity_id() == id)
        else {
            return;
        };
        let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        if scope != ApprovalScope::Once && !pending.options_open {
            return;
        }
        let mut context = pending.context;
        if let Some(sid) = pending.operation.session_id() {
            let current = self
                .internal_tool_preflight_terminal(sid, cx)
                .ok()
                .filter(|info| {
                    info.session_tag.is_some() && info.session_tag == pending.session_tag
                });
            let Some(current) = current else {
                self.toast(Tone::Warning, words.approval_stale, None, cx);
                self.ai_reject_pending_tool(conv_id, id, Some(words.approval_stale), cx);
                return;
            };
            if matches!(
                pending.operation,
                AiPendingOperation::Write(ApprovalOperation::ExecuteTerminalCommand { .. })
            ) && (pending.input_revision != Some(current.input_revision)
                || current
                    .session_tag
                    .and_then(|tag| self.pane_for(tag.session))
                    .is_some_and(|pane| pane.read(cx).has_unsubmitted_input()))
            {
                self.toast(Tone::Warning, words.terminal_draft_conflict, None, cx);
                self.ai_reject_pending_tool(conv_id, id, Some(words.terminal_draft_conflict), cx);
                return;
            }
            context.is_alternate_screen = current.is_alternate_screen;
        }
        let final_op = match &pending.operation {
            AiPendingOperation::Read { .. } | AiPendingOperation::ExternalMcp { .. } => None,
            AiPendingOperation::Write(operation) => {
                let updated = match &pending.payload_editor {
                    Some(editor) => ai_apply_edited_payload(operation, editor.read(cx).text()),
                    None => operation.clone(),
                };
                if let Err(reason) = updated.validate_terminal_input() {
                    self.toast(Tone::Warning, words.approval_invalid, Some(reason), cx);
                    return;
                }
                if !self.approval_host_is_current(&updated) {
                    self.toast(Tone::Warning, words.approval_stale, None, cx);
                    self.ai_reject_pending_tool(conv_id, id, Some(words.approval_stale), cx);
                    return;
                }
                Some(updated)
            }
        };
        let tool = pending.operation.tool_name().to_owned();
        let is_ext_mcp = matches!(pending.operation, AiPendingOperation::ExternalMcp { .. });
        let risk = if is_ext_mcp {
            Some(pending.risk.clone())
        } else {
            final_op
                .as_ref()
                .map(|op| assess_approval_risk_with_context(op, context))
        };
        let decision = if is_ext_mcp {
            if let AiPendingOperation::ExternalMcp {
                server_id,
                raw_tool_name,
                ..
            } = &pending.operation
            {
                let server = self.ext_mcp.library.get(*server_id);
                let default_grant = server.map(|s| s.default_grant);
                let tool_override = server.and_then(|s| {
                    s.tool_overrides
                        .iter()
                        .find(|o| o.tool_name == *raw_tool_name)
                        .map(|o| o.grant)
                });
                match self.tool_policy().decide_external_mcp(
                    default_grant,
                    tool_override,
                    pending.risk.is_high(),
                ) {
                    ExternalMcpDecision::Deny => PolicyDecision::Deny(DenyReason::CapabilityNever(
                        Capability::ExecuteCommand,
                    )),
                    ExternalMcpDecision::Run => PolicyDecision::Run,
                    ExternalMcpDecision::Ask => PolicyDecision::Ask,
                }
            } else {
                PolicyDecision::Ask
            }
        } else {
            self.tool_policy().decide(
                &tool,
                final_op
                    .as_ref()
                    .and_then(ApprovalOperation::terminal_input),
                risk.as_ref().is_some_and(|risk| risk.is_high()),
            )
        };
        if !matches!(decision, PolicyDecision::Deny(_))
            && let (Some(updated), Some(risk), AiPendingOperation::Write(original)) =
                (&final_op, risk, &pending.operation)
            && risk.is_high()
            && (scope != ApprovalScope::Once
                || ((updated != original || context != pending.context)
                    && pending.recheck.as_deref() != Some(updated.full_content())))
        {
            if let Some(card) = self.ai_pending_card_mut(conv_id, id) {
                card.context = context;
                card.risk = risk;
                card.recheck = Some(updated.full_content().to_owned());
                card.body_scroll.set_offset(Default::default());
                card.expanded = true;
                card.options_open = false;
                card.editing = false;
            }
            self.toast(Tone::Warning, words.approval_changed, None, cx);
            cx.notify();
            return;
        }
        let Some(pending) = self
            .ai_panel
            .streams
            .get_mut(conv_id)
            .and_then(|s| s.current_approval.take())
        else {
            return;
        };
        if let PolicyDecision::Deny(reason) = decision {
            let target = Some(ai_pending_target_label(&pending.operation));
            let summary = self.ai_redacted_summary(
                final_op
                    .as_ref()
                    .and_then(ApprovalOperation::terminal_input)
                    .unwrap_or(&pending.call.arguments),
            );
            self.ai_refuse_by_policy(conv_id, pending.call, target, summary, &reason, cx);
            self.toast(Tone::Warning, words.tool_status_policy_denied, None, cx);
            return;
        }
        match scope {
            ApprovalScope::Once => {}
            ApprovalScope::Chat => self.ai_panel.allow_tool_in_session(conv_id, &tool),
            ApprovalScope::Always => {
                if let Some(capability) = Capability::for_tool(&tool) {
                    self.always_allow_capability(capability, cx);
                }
            }
        }
        if let Some(operation) = final_op {
            self.ai_execute_approved_operation(
                conv_id,
                pending.call,
                operation,
                pending.execute_options,
                pending.started_at,
                cx,
            );
        } else if let AiPendingOperation::Read {
            session_id,
            mut args,
            ..
        } = pending.operation
        {
            // Even a model that sent null or an array must not fall back to
            // whichever tab became active while the decision was pending.
            if !args.is_object() {
                args = serde_json::json!({});
            }
            args["session_id"] = serde_json::Value::String(session_id);
            self.ai_execute_read_only_tool(conv_id, pending.call, args, cx);
        } else if let AiPendingOperation::ExternalMcp {
            server_id,
            server_name,
            raw_tool_name,
            args,
            ..
        } = pending.operation
        {
            self.ai_execute_external_mcp_tool(
                conv_id,
                pending.call,
                server_id,
                server_name,
                raw_tool_name,
                args,
                McpAuditOutcome::Approved,
                pending.risk.is_high(),
                pending.started_at,
                cx,
            );
        }
    }

    /// Only an explicit rejection shares the reason field with the model. A
    /// failed preflight reports the failure and leaves any draft reason private.
    fn ai_reject_pending_tool(
        &mut self,
        conv_id: &str,
        id: gpui::EntityId,
        failure: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.ai_pending_card_mut(conv_id, id).is_none() {
            return;
        }
        let Some(pending) = self
            .ai_panel
            .streams
            .get_mut(conv_id)
            .and_then(|s| s.current_approval.take())
        else {
            return;
        };
        let reason = pending.deny_reason.read(cx).text().trim().to_owned();
        let target = Some(ai_pending_target_label(&pending.operation));
        let input_summary = self.ai_redacted_summary(&pending.call.arguments);
        let feedback = if let Some(failure) = failure {
            failure.to_owned()
        } else if reason.is_empty() {
            "User denied this tool request.".to_owned()
        } else {
            format!("User denied this tool request. Reason: {reason}")
        };
        let dur = pending.started_at.elapsed().as_millis() as u64;
        if let AiPendingOperation::ExternalMcp {
            server_name,
            raw_tool_name,
            ..
        } = &pending.operation
        {
            self.ai_record_external_mcp_audit(
                server_name,
                &pending.call.name,
                raw_tool_name,
                McpAuditOutcome::Denied,
                dur,
                Some(&feedback),
                pending.risk.is_high(),
                cx,
            );
        }
        // When the user explicitly rejects a step inside a multi-step execution plan
        // (`steps.len() >= 2`), immediately abort remaining unexecuted steps as `Skipped`
        // while preserving any previously completed step results (R6).
        let abort_remaining_plan = failure.is_none()
            && self.ai_panel.streams.get(conv_id).is_some_and(|s| {
                s.plan.as_ref().is_some_and(|p| p.steps.len() >= 2) && !s.pending_calls.is_empty()
            });
        if abort_remaining_plan && let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            stream.cancel_remaining_requested = true;
        }
        self.ai_finish_tool_call(
            conv_id,
            pending.call,
            target,
            if failure.is_some() { "error" } else { "denied" },
            input_summary,
            feedback,
            false,
            true,
            dur,
            cx,
        );
    }

    /// Cancels any pending or queued built-in AI Runbook note tool approvals/calls and
    /// revokes in-memory per-session allow grants for note write tools when the Runbook
    /// Notes module is disabled (R1, R3).
    pub(super) fn ai_cancel_note_approvals(&mut self, cx: &mut Context<Self>) {
        const DISABLED_MSG: &str = "Runbook notes module was disabled.";
        let mut changed = false;

        // 1. Revoke per-session allow grants for note write tools across all conversations.
        for allowed in self.ai_panel.session_allowed_tools.values_mut() {
            changed |= allowed.remove("create_note");
            changed |= allowed.remove("update_note");
            changed |= allowed.remove("append_note");
        }
        self.ai_panel
            .session_allowed_tools
            .retain(|_, set| !set.is_empty());

        // 2. Cancel active note tool approvals and queued note tool calls in all streams.
        let conv_ids: Vec<String> = self.ai_panel.streams.keys().cloned().collect();
        let mut advance_convs: Vec<String> = Vec::new();
        let token = self.mcp.token();
        let summarize = |raw: &str| -> Option<String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == "{}" {
                return None;
            }
            let scrubbed = redact_sensitive_text_with_secret(trimmed, token.as_ref());
            Some(truncate_tool_summary(&scrubbed.text))
        };

        for conv_id in conv_ids {
            let mut cancelled_current = false;
            if let Some(stream) = self.ai_panel.streams.get_mut(&conv_id) {
                if let Some(pending) = stream.current_approval.as_ref()
                    && matches!(
                        pending.operation,
                        AiPendingOperation::Write(
                            ApprovalOperation::CreateNote { .. }
                                | ApprovalOperation::UpdateNote { .. }
                                | ApprovalOperation::AppendNote { .. }
                        )
                    )
                    && let Some(pending) = stream.current_approval.take()
                {
                    let target = Some(ai_pending_target_label(&pending.operation));
                    let input_summary = summarize(&pending.call.arguments);
                    let dur = pending.started_at.elapsed().as_millis() as u64;
                    stream.running_tool = None;
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: pending.call.name.clone(),
                        target,
                        status: "cancelled".to_owned(),
                        input_summary,
                        result_summary: Some(DISABLED_MSG.to_owned()),
                        redacted: false,
                        duration_ms: Some(dur),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        pending.call.id,
                        Some(pending.call.name),
                        DISABLED_MSG.to_owned(),
                        true,
                    ));
                    cancelled_current = true;
                    changed = true;
                }

                if !stream.pending_calls.is_empty() {
                    let mut remaining = VecDeque::with_capacity(stream.pending_calls.len());
                    while let Some(call) = stream.pending_calls.pop_front() {
                        if matches!(
                            call.name.as_str(),
                            "create_note"
                                | "update_note"
                                | "append_note"
                                | "search_notes"
                                | "get_note"
                        ) {
                            let input_summary = summarize(&call.arguments);
                            stream.tool_records.push(AiStoredToolRecord {
                                tool_name: call.name.clone(),
                                target: None,
                                status: "cancelled".to_owned(),
                                input_summary,
                                result_summary: Some(DISABLED_MSG.to_owned()),
                                redacted: false,
                                duration_ms: Some(0),
                            });
                            stream.wire_messages.push(ChatMessage::tool_result(
                                call.id,
                                Some(call.name),
                                DISABLED_MSG.to_owned(),
                                true,
                            ));
                            changed = true;
                        } else {
                            remaining.push_back(call);
                        }
                    }
                    stream.pending_calls = remaining;
                }
            }
            if cancelled_current {
                advance_convs.push(conv_id);
            }
        }

        if self.ai_enabled {
            for conv_id in advance_convs {
                self.ai_process_next_tool_call(&conv_id, cx);
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Executes an already-approved (or non-high-risk session-allowed) [`ApprovalOperation`]
    /// through Shellune's shared `internal_tool_*` backend helpers (R3, R7, R11).
    fn ai_execute_approved_operation(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        operation: ApprovalOperation,
        execute_options: Option<ExecuteCommandOptions>,
        started: Instant,
        cx: &mut Context<Self>,
    ) {
        let target = Some(ai_operation_target_label(&operation));
        let input_summary = self.ai_redacted_summary(&ai_operation_payload_preview(&operation));

        match operation {
            ApprovalOperation::InsertTerminalText {
                session_id, text, ..
            } => match self.internal_tool_insert_terminal_text(&session_id, &text, cx) {
                Ok(res) => {
                    let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_owned());
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "ok",
                        input_summary,
                        json,
                        false,
                        false,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
                Err(err) => {
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "error",
                        input_summary,
                        err.to_string(),
                        false,
                        true,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
            },
            ApprovalOperation::ExecuteTerminalCommand {
                session_id,
                command,
                ..
            } => {
                let opts = execute_options.unwrap_or_default();
                let rx =
                    self.internal_tool_execute_terminal_command(&session_id, &command, opts, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| {
                        use shellune_mcp::CommandStatus;
                        let status = match val.command_status() {
                            CommandStatus::Submitted => "submitted",
                            CommandStatus::Succeeded => "ok",
                            CommandStatus::Failed => "error",
                            CommandStatus::Unknown => "command_unknown",
                            CommandStatus::TimedOut => "command_timed_out",
                            CommandStatus::WaitCancelled => "command_wait_cancelled",
                        };
                        ai_serialized_tool_result(serde_json::to_string(&val), status)
                    },
                    cx,
                );
            }
            ApprovalOperation::CreateNote {
                title,
                tags,
                scope,
                body,
            } => {
                let parsed_scope = match parse_ai_note_scope(&scope) {
                    Ok(s) => s,
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            target,
                            "error",
                            input_summary,
                            err,
                            false,
                            true,
                            0,
                            cx,
                        );
                        return;
                    }
                };
                match self.internal_tool_create_note(
                    CreateNoteInput {
                        title,
                        tags,
                        scope: parsed_scope,
                        body,
                    },
                    cx,
                ) {
                    Ok(res) => {
                        let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_owned());
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            target,
                            "ok",
                            input_summary,
                            json,
                            false,
                            false,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                    Err(err) => {
                        self.ai_finish_tool_call(
                            conv_id,
                            call,
                            target,
                            "error",
                            input_summary,
                            err.to_string(),
                            false,
                            true,
                            started.elapsed().as_millis() as u64,
                            cx,
                        );
                    }
                }
            }
            ApprovalOperation::UpdateNote {
                note_id,
                title,
                tags,
                body,
                ..
            } => match self.internal_tool_update_note(
                UpdateNoteInput {
                    note_id,
                    title,
                    tags,
                    body,
                },
                cx,
            ) {
                Ok(res) => {
                    let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_owned());
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "ok",
                        input_summary,
                        json,
                        false,
                        false,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
                Err(err) => {
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "error",
                        input_summary,
                        err.to_string(),
                        false,
                        true,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
            },
            ApprovalOperation::AppendNote {
                note_id, addition, ..
            } => match self.internal_tool_append_note(&note_id, &addition, cx) {
                Ok(res) => {
                    let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_owned());
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "ok",
                        input_summary,
                        json,
                        false,
                        false,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
                Err(err) => {
                    self.ai_finish_tool_call(
                        conv_id,
                        call,
                        target,
                        "error",
                        input_summary,
                        err.to_string(),
                        false,
                        true,
                        started.elapsed().as_millis() as u64,
                        cx,
                    );
                }
            },
            ApprovalOperation::ConnectHost { host_id, .. } => {
                let rx = self.internal_tool_connect_host(&host_id, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            ApprovalOperation::SftpWriteFile {
                session_id,
                remote_path,
                content,
                ..
            } => {
                let rx = self.internal_tool_sftp_write_file(&session_id, remote_path, content, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            ApprovalOperation::SftpUploadFile {
                session_id,
                local_path,
                remote_path,
                ..
            } => {
                let rx =
                    self.internal_tool_sftp_upload_file(&session_id, local_path, remote_path, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            ApprovalOperation::SftpDownloadFile {
                session_id,
                remote_path,
                local_path,
                ..
            } => {
                let rx =
                    self.internal_tool_sftp_download_file(&session_id, remote_path, local_path, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            ApprovalOperation::SftpDeletePath {
                session_id,
                remote_path,
                recursive,
                ..
            } => {
                let rx =
                    self.internal_tool_sftp_delete_path(&session_id, remote_path, recursive, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
            ApprovalOperation::SftpRenamePath {
                session_id,
                from_path,
                to_path,
                ..
            } => {
                let rx = self.internal_tool_sftp_rename_path(&session_id, from_path, to_path, cx);
                self.ai_await_async_tool(
                    conv_id,
                    call,
                    target,
                    input_summary,
                    started,
                    rx,
                    |val| ai_serialized_tool_result(serde_json::to_string(&val), "ok"),
                    cx,
                );
            }
        }
    }

    /// Records the redacted `AiStoredToolRecord`, appends `ChatMessage::tool_result` to
    /// `wire_messages`, and advances to the next pending tool call or next LLM round.
    #[allow(clippy::too_many_arguments)]
    fn ai_finish_tool_call(
        &mut self,
        conv_id: &str,
        call: AiToolCall,
        target: Option<String>,
        status: &str,
        input_summary: Option<String>,
        result_text: String,
        already_redacted: bool,
        is_error: bool,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let token = self.mcp.token();
        let scrubbed_result = redact_sensitive_text_with_secret(&result_text, token.as_ref());
        let redacted = already_redacted || scrubbed_result.redacted;
        let result_summary = Some(truncate_tool_summary(&scrubbed_result.text));
        if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            let plan_status = activity::plan_status(status);
            stream.set_plan_step_status(&call.id, plan_status, result_summary.clone());
            stream.running_tool = None;
            stream.tool_records.push(AiStoredToolRecord {
                tool_name: call.name.clone(),
                target,
                status: status.to_owned(),
                input_summary,
                result_summary,
                redacted,
                duration_ms: Some(duration_ms),
            });
            stream.wire_messages.push(ChatMessage::tool_result(
                call.id,
                Some(call.name),
                scrubbed_result.text,
                is_error,
            ));
        } else {
            return;
        }
        let conv_owned = conv_id.to_owned();
        self.ai_process_next_tool_call(&conv_owned, cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Unified Multi-File Diff Approval Batch (R6)
    // -----------------------------------------------------------------------

    /// Groups `>= 2` contiguous `sftp_write_file` tool calls at the front of
    /// `stream.pending_calls` into a unified Multi-File Diff Review batch when
    /// at least two of them require interactive approval under `ToolPolicy` (R6).
    fn ai_try_start_multi_file_diff_batch(
        &mut self,
        conv_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let contiguous_count = {
            let Some(stream) = self.ai_panel.streams.get(conv_id) else {
                return false;
            };
            stream
                .pending_calls
                .iter()
                .take_while(|call| call.name == "sftp_write_file")
                .count()
        };
        if contiguous_count < 2 {
            return false;
        }

        // Peek and build operations for every contiguous sftp_write_file call.
        let calls: Vec<AiToolCall> = {
            let Some(stream) = self.ai_panel.streams.get(conv_id) else {
                return false;
            };
            stream
                .pending_calls
                .iter()
                .take(contiguous_count)
                .cloned()
                .collect()
        };

        let mut prepared = Vec::with_capacity(calls.len());
        let mut ask_count = 0usize;
        for call in &calls {
            let Ok(args) = call.parsed_arguments() else {
                return false;
            };
            let Ok((op, ctx, _)) = self.ai_build_approval_operation("sftp_write_file", &args, cx)
            else {
                return false;
            };
            if op.validate_terminal_input().is_err() {
                return false;
            }
            let risk = assess_approval_risk_with_context(&op, ctx);
            let requires_explicit = ai_approval_requires_explicit_gate(&risk);
            let decision = self.tool_policy().decide(
                "sftp_write_file",
                op.terminal_input(),
                requires_explicit,
            );
            match decision {
                PolicyDecision::Deny(_) => return false,
                PolicyDecision::Run => {
                    // Only group when files actually need interactive review.
                    return false;
                }
                PolicyDecision::Ask => {
                    if !requires_explicit
                        && self
                            .ai_panel
                            .is_tool_allowed_in_session(conv_id, "sftp_write_file")
                    {
                        return false;
                    }
                    ask_count += 1;
                }
            }
            let session_tag = op
                .session_id()
                .and_then(|sid| self.internal_tool_preflight_terminal(sid, cx).ok())
                .and_then(|info| info.session_tag);
            prepared.push((call.clone(), op, ctx, risk, session_tag));
        }

        if ask_count < 2 {
            return false;
        }

        // Pop the contiguous batch from `pending_calls` and preflight all diffs asynchronously.
        let Some(request_id) = self.ai_panel.streams.get_mut(conv_id).map(|stream| {
            for _ in 0..contiguous_count {
                let _ = stream.pending_calls.pop_front();
            }
            for (call, _, _, _, _) in &prepared {
                stream.set_plan_step_status(&call.id, AiPlanStepStatus::Running, None);
            }
            stream.running_tool = Some("sftp_write_file".to_owned());
            stream.request_id
        }) else {
            return false;
        };

        let mut receivers = Vec::with_capacity(prepared.len());
        for (call, op, ctx, risk, session_tag) in prepared {
            let (session_id, remote_path, proposed) = match &op {
                ApprovalOperation::SftpWriteFile {
                    session_id,
                    remote_path,
                    content,
                    ..
                } => (session_id.clone(), remote_path.clone(), content.clone()),
                _ => continue,
            };
            let rx = self.internal_tool_sftp_read_file_for_diff(
                &session_id,
                remote_path,
                DEFAULT_SFTP_READ_MAX_BYTES,
                cx,
            );
            receivers.push((call, op, ctx, risk, session_tag, proposed, rx));
        }

        self.ai_spawn_multi_file_preflight_batch(conv_id.to_owned(), request_id, receivers, cx);
        true
    }

    #[allow(clippy::type_complexity)]
    fn ai_spawn_multi_file_preflight_batch(
        &mut self,
        conv_owned: String,
        request_id: u64,
        receivers: Vec<(
            AiToolCall,
            ApprovalOperation,
            ApprovalContext,
            ApprovalRiskAssessment,
            Option<shellune_core::EventTag>,
            String,
            oneshot::Receiver<
                Result<shellune_mcp::McpSftpReadFileResult, shellune_mcp::McpBackendError>,
            >,
        )>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |view, cx| {
            let mut results = Vec::with_capacity(receivers.len());
            for (call, op, ctx, risk, session_tag, proposed, rx) in receivers {
                let read_res = rx.await;
                let preview = match read_res {
                    Ok(res) => SftpWritePreview::from_read_result(
                        res,
                        &proposed,
                        DEFAULT_SFTP_READ_MAX_BYTES,
                    ),
                    Err(_) => SftpWritePreview::read_failed("preflight diff read was cancelled"),
                };
                results.push((call, op, ctx, risk, session_tag, preview));
            }
            let _ = view.update(cx, |this, cx| {
                let Some((same_request, cancelled, cancel_remaining)) =
                    this.ai_panel.streams.get(&conv_owned).map(|s| {
                        (
                            s.request_id == request_id,
                            s.cancel.load(std::sync::atomic::Ordering::Acquire),
                            s.cancel_remaining_requested,
                        )
                    })
                else {
                    return;
                };
                if !same_request || cancelled {
                    return;
                }
                if let Some(stream) = this.ai_panel.streams.get_mut(&conv_owned) {
                    stream.running_tool = None;
                }
                if cancel_remaining {
                    if let Some(stream) = this.ai_panel.streams.get_mut(&conv_owned) {
                        for (call, op, _, _, _, _) in results {
                            stream.set_plan_step_status(
                                &call.id,
                                AiPlanStepStatus::Skipped,
                                Some("Cancelled remaining steps".to_owned()),
                            );
                            stream.tool_records.push(AiStoredToolRecord {
                                tool_name: call.name.clone(),
                                target: Some(ai_operation_target_label(&op)),
                                status: "skipped".to_owned(),
                                input_summary: None,
                                result_summary: Some(
                                    "Skipped because remaining steps were cancelled.".to_owned(),
                                ),
                                redacted: false,
                                duration_ms: Some(0),
                            });
                            stream.wire_messages.push(ChatMessage::tool_result(
                                call.id,
                                Some(call.name),
                                "Skipped: user cancelled remaining execution plan steps."
                                    .to_owned(),
                                true,
                            ));
                        }
                    }
                    this.ai_drain_remaining_as_skipped(&conv_owned);
                    this.ai_finalize_stream(&conv_owned, false, cx);
                    return;
                }
                let token = this.mcp.token();
                let items_in: Vec<_> = results
                    .into_iter()
                    .map(|(call, op, ctx, risk, session_tag, preview)| {
                        let preview =
                            super::mcp::redact_sftp_write_preview_error(preview, token.as_ref());
                        (call, op, ctx, risk, session_tag, preview)
                    })
                    .collect();
                this.ai_present_multi_file_batch(&conv_owned, items_in, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Builds and displays an [`AiMultiFileApprovalBatch`] with per-file live diff
    /// & risk editors (R6).
    fn ai_present_multi_file_batch(
        &mut self,
        conv_id: &str,
        entries: Vec<(
            AiToolCall,
            ApprovalOperation,
            ApprovalContext,
            ApprovalRiskAssessment,
            Option<shellune_core::EventTag>,
            SftpWritePreview,
        )>,
        cx: &mut Context<Self>,
    ) {
        let metrics = self.metrics();
        let mut items = Vec::with_capacity(entries.len());
        for (idx, (call, operation, context, risk, session_tag, preview)) in
            entries.into_iter().enumerate()
        {
            let initial = ai_editable_payload_text(&operation).unwrap_or_default();
            let diff = preview.diff().clone();
            let conv_obs = conv_id.to_owned();
            let editor = cx.new(|cx| {
                TextArea::new(initial, metrics.scale(AI_APPROVAL_PAYLOAD_MAX_HEIGHT), cx)
            });
            cx.observe(&editor, move |this, area, cx| {
                let updated_text = area.read(cx).text().to_owned();
                if let Some(stream) = this.ai_panel.streams.get_mut(&conv_obs)
                    && let Some(batch) = stream.current_multi_file_approval.as_mut()
                    && let Some(item) = batch.items.get_mut(idx)
                    && item.payload_editor.entity_id() == area.entity_id()
                {
                    let original = item.operation.full_content();
                    if item.edited.as_deref().unwrap_or(original) == updated_text {
                        return;
                    }
                    item.edited =
                        (original != updated_text).then(|| Arc::from(updated_text.as_str()));
                    if item
                        .recheck
                        .as_ref()
                        .is_some_and(|text| text != &updated_text)
                    {
                        item.recheck = None;
                    }
                    let preview_op = ai_apply_edited_payload(&item.operation, &updated_text);
                    item.risk = assess_approval_risk_with_context(&preview_op, item.context);
                    item.sftp_write_diff = item.sftp_write_preview.recompute(&updated_text);
                    cx.notify();
                }
            })
            .detach();
            items.push(AiMultiFileApprovalItem {
                call,
                operation,
                context,
                risk,
                sftp_write_preview: preview,
                sftp_write_diff: diff,
                payload_editor: editor,
                edited: None,
                approved: true,
                recheck: None,
                session_tag,
            });
        }
        self.ai_prepare_split_review(conv_id);
        let deny_placeholder =
            copy::ai_for(self.workspace.locale()).approval_deny_reason_placeholder;
        let deny_reason = cx.new(|cx| TextField::new(deny_placeholder, cx));
        if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            for item in &items {
                stream.set_plan_step_status(
                    &item.call.id,
                    AiPlanStepStatus::AwaitingApproval,
                    None,
                );
            }
            stream.current_multi_file_approval = Some(AiMultiFileApprovalBatch {
                items,
                selected_index: 0,
                editing: false,
                expanded: false,
                files_scroll: gpui::ScrollHandle::new(),
                body_scroll: gpui::ScrollHandle::new(),
                file_focus: cx.focus_handle().tab_stop(true),
                review_focus: cx.focus_handle().tab_stop(false),
                deny_focus: cx.focus_handle().tab_stop(true),
                deny_reason,
                started_at: Instant::now(),
            });
        }
        if conv_id == self.ai_conversation_id() {
            let slack = self.metrics().scale(AI_FOLLOW_SLACK);
            self.ai_panel.sync_transcript(conv_id, slack);
            let _ = self.ai_panel.new_content();
        }
        cx.notify();
    }

    /// Applies selected files in [`AiMultiFileApprovalBatch`] and rejects unchecked files,
    /// enforcing `ToolPolicy` and high-risk edit recheck per file (R6, R11).
    pub(crate) fn ai_apply_multi_file_batch(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        // First pass: validate every approved item and run high-risk edit recheck before taking batch.
        let mut recheck_needed: Option<(usize, ApprovalRiskAssessment, String)> = None;
        let mut evaluated: Vec<(bool, ApprovalOperation, PolicyDecision)> = Vec::new();
        {
            let Some(batch) = self
                .ai_panel
                .streams
                .get(conv_id)
                .and_then(|s| s.current_multi_file_approval.as_ref())
            else {
                return;
            };
            for (idx, item) in batch.items.iter().enumerate() {
                if item.approved
                    && let Some(sid) = item.operation.session_id()
                {
                    let still_same_session = self
                        .internal_tool_preflight_terminal(sid, cx)
                        .ok()
                        .is_some_and(|info| {
                            info.session_tag.is_some() && info.session_tag == item.session_tag
                        });
                    if !still_same_session {
                        self.toast(Tone::Warning, words.approval_stale, None, cx);
                        self.ai_deny_multi_file_batch(conv_id, cx);
                        return;
                    }
                }
                let updated =
                    ai_apply_edited_payload(&item.operation, item.payload_editor.read(cx).text());
                let risk = assess_approval_risk_with_context(&updated, item.context);
                let decision = self.tool_policy().decide(
                    "sftp_write_file",
                    updated.terminal_input(),
                    risk.is_high(),
                );
                if item.approved
                    && !matches!(decision, PolicyDecision::Deny(_))
                    && risk.is_high()
                    && updated != item.operation
                    && item.recheck.as_deref() != Some(updated.full_content())
                {
                    recheck_needed = Some((idx, risk, updated.full_content().to_owned()));
                    break;
                }
                evaluated.push((item.approved, updated, decision));
            }
        }
        if let Some((idx, risk, content)) = recheck_needed {
            if let Some(batch) = self
                .ai_panel
                .streams
                .get_mut(conv_id)
                .and_then(|s| s.current_multi_file_approval.as_mut())
            {
                batch.selected_index = idx;
                batch.files_scroll.scroll_to_item(idx);
                batch.body_scroll.set_offset(Default::default());
                batch.editing = false;
                batch.expanded = true;
                if let Some(item) = batch.items.get_mut(idx) {
                    item.risk = risk;
                    item.recheck = Some(content);
                }
            }
            self.toast(Tone::Warning, words.approval_changed, None, cx);
            cx.notify();
            return;
        }

        let Some(batch) = self
            .ai_panel
            .streams
            .get_mut(conv_id)
            .and_then(|s| s.current_multi_file_approval.take())
        else {
            return;
        };
        let dur = batch.started_at.elapsed().as_millis() as u64;
        let all_user_rejected = !batch.items.is_empty() && batch.items.iter().all(|i| !i.approved);
        let mut to_execute = VecDeque::new();

        for (item, (approved, final_op, decision)) in batch.items.into_iter().zip(evaluated) {
            let target = Some(ai_operation_target_label(&final_op));
            let input_summary = self.ai_redacted_summary(&item.call.arguments);
            if !approved {
                if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                    stream.set_plan_step_status(
                        &item.call.id,
                        AiPlanStepStatus::Denied,
                        Some("Rejected in multi-file Diff review".to_owned()),
                    );
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: item.call.name.clone(),
                        target,
                        status: "denied".to_owned(),
                        input_summary,
                        result_summary: Some("User rejected this file change.".to_owned()),
                        redacted: false,
                        duration_ms: Some(dur),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        item.call.id,
                        Some(item.call.name),
                        "User rejected this file change in multi-file Diff review.".to_owned(),
                        true,
                    ));
                }
                continue;
            }
            if let PolicyDecision::Deny(reason) = decision {
                let message = format!(
                    "Refused by the Shellune tool policy: {reason}. The user decides this in Settings; do not retry the same call."
                );
                if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                    stream.set_plan_step_status(
                        &item.call.id,
                        AiPlanStepStatus::Denied,
                        Some(message.clone()),
                    );
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: item.call.name.clone(),
                        target,
                        status: AI_TOOL_STATUS_POLICY_DENIED.to_owned(),
                        input_summary,
                        result_summary: Some(message.clone()),
                        redacted: false,
                        duration_ms: Some(dur),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        item.call.id,
                        Some(item.call.name),
                        message,
                        true,
                    ));
                }
                continue;
            }
            to_execute.push_back(ApprovedFile {
                call: item.call,
                operation: final_op,
                input_summary,
                session_tag: item.session_tag,
            });
        }

        if to_execute.is_empty() {
            let abort_remaining_plan = all_user_rejected
                && self.ai_panel.streams.get(conv_id).is_some_and(|s| {
                    s.plan.as_ref().is_some_and(|p| p.steps.len() >= 2)
                        && !s.pending_calls.is_empty()
                });
            if abort_remaining_plan && let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                stream.cancel_remaining_requested = true;
            }
            self.ai_process_next_tool_call(conv_id, cx);
            cx.notify();
            return;
        }
        self.ai_execute_multi_file_queue(conv_id.to_owned(), to_execute, cx);
    }

    fn ai_execute_multi_file_queue(
        &mut self,
        conv_id: String,
        mut queue: VecDeque<ApprovedFile>,
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.ai_panel.streams.get(&conv_id) else {
            return;
        };
        let cancelled = stream.cancel_remaining_requested
            || stream.cancel.load(std::sync::atomic::Ordering::Acquire);
        // The next operation may start much later than the click. A reconnect
        // preserves the session ID while replacing its SFTP transport.
        let stop = if cancelled {
            Some("Skipped because remaining steps were cancelled.")
        } else if let Some(next) = queue.front() {
            let current = next
                .operation
                .session_id()
                .and_then(|sid| self.internal_tool_preflight_terminal(sid, cx).ok())
                .and_then(|info| info.session_tag);
            if current.is_none() || current != next.session_tag {
                Some(copy::tool_policy_ux::tool_policy_for(self.workspace.locale()).approval_stale)
            } else if matches!(
                self.tool_policy().decide("sftp_write_file", None, true),
                PolicyDecision::Deny(_)
            ) {
                Some(copy::workbench_ux::workbench_ux_for(self.workspace.locale()).ai_diff_revoked)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(reason) = stop {
            if !cancelled {
                self.toast(Tone::Warning, reason, None, cx);
            }
            if let Some(stream) = self.ai_panel.streams.get_mut(&conv_id) {
                for ApprovedFile {
                    call,
                    operation,
                    input_summary,
                    ..
                } in queue
                {
                    stream.set_plan_step_status(
                        &call.id,
                        AiPlanStepStatus::Skipped,
                        Some(reason.to_owned()),
                    );
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: call.name.clone(),
                        target: Some(ai_operation_target_label(&operation)),
                        status: "skipped".to_owned(),
                        input_summary,
                        result_summary: Some(reason.to_owned()),
                        redacted: false,
                        duration_ms: Some(0),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        call.id,
                        Some(call.name),
                        reason.to_owned(),
                        true,
                    ));
                }
            }
            self.ai_drain_remaining_as_skipped(&conv_id);
            self.ai_finalize_stream(&conv_id, false, cx);
            return;
        }
        let Some(ApprovedFile {
            call,
            operation: op,
            input_summary,
            ..
        }) = queue.pop_front()
        else {
            self.ai_process_next_tool_call(&conv_id, cx);
            cx.notify();
            return;
        };
        let started = Instant::now();
        let target = Some(ai_operation_target_label(&op));
        let (session_id, remote_path, content) = match op {
            ApprovalOperation::SftpWriteFile {
                session_id,
                remote_path,
                content,
                ..
            } => (session_id, remote_path, content),
            _ => {
                self.ai_execute_multi_file_queue(conv_id, queue, cx);
                return;
            }
        };
        let expected_request_id = self.ai_panel.streams.get_mut(&conv_id).map(|stream| {
            stream.running_tool = Some(call.name.clone());
            stream.set_plan_step_status(&call.id, AiPlanStepStatus::Running, None);
            stream.request_id
        });
        let Some(expected_request_id) = expected_request_id else {
            return;
        };
        let rx = self.internal_tool_sftp_write_file(&session_id, remote_path, content, cx);
        cx.spawn(async move |view, cx| {
            let res = rx.await;
            let _ = view.update(cx, |this, cx| {
                if this.ai_panel.streams.get(&conv_id).map(|s| s.request_id)
                    != Some(expected_request_id)
                {
                    return;
                }
                let dur = started.elapsed().as_millis() as u64;
                let (status, result_text, is_error) = match res {
                    Ok(Ok(val)) => {
                        let (json, st) =
                            ai_serialized_tool_result(serde_json::to_string(&val), "ok");
                        (st, json, st == "error")
                    }
                    Ok(Err(err)) => ("error", err.to_string(), true),
                    Err(_) => ("error", "SFTP write cancelled".to_owned(), true),
                };
                let token = this.mcp.token();
                let scrubbed = redact_sensitive_text_with_secret(&result_text, token.as_ref());
                let summary = Some(truncate_tool_summary(&scrubbed.text));
                if let Some(stream) = this.ai_panel.streams.get_mut(&conv_id) {
                    stream.running_tool = None;
                    stream.set_plan_step_status(
                        &call.id,
                        if is_error {
                            AiPlanStepStatus::Failed
                        } else {
                            AiPlanStepStatus::Completed
                        },
                        summary.clone(),
                    );
                    stream.tool_records.push(AiStoredToolRecord {
                        tool_name: call.name.clone(),
                        target,
                        status: status.to_owned(),
                        input_summary,
                        result_summary: summary,
                        redacted: scrubbed.redacted,
                        duration_ms: Some(dur),
                    });
                    stream.wire_messages.push(ChatMessage::tool_result(
                        call.id,
                        Some(call.name),
                        scrubbed.text,
                        is_error,
                    ));
                }
                this.ai_execute_multi_file_queue(conv_id, queue, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Denies every file in the active [`AiMultiFileApprovalBatch`] with zero writes (R6).
    pub(crate) fn ai_deny_multi_file_batch(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        let Some(batch) = self
            .ai_panel
            .streams
            .get_mut(conv_id)
            .and_then(|s| s.current_multi_file_approval.take())
        else {
            return;
        };
        let reason = batch.deny_reason.read(cx).text().trim().to_owned();
        let feedback = if reason.is_empty() {
            "User denied all file changes in multi-file Diff review.".to_owned()
        } else {
            format!("User denied all file changes. Reason: {reason}")
        };
        let dur = batch.started_at.elapsed().as_millis() as u64;
        for item in batch.items {
            let target = Some(ai_operation_target_label(&item.operation));
            let input_summary = self.ai_redacted_summary(&item.call.arguments);
            if let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
                stream.set_plan_step_status(
                    &item.call.id,
                    AiPlanStepStatus::Denied,
                    Some(feedback.clone()),
                );
                stream.tool_records.push(AiStoredToolRecord {
                    tool_name: item.call.name.clone(),
                    target,
                    status: "denied".to_owned(),
                    input_summary,
                    result_summary: Some(feedback.clone()),
                    redacted: false,
                    duration_ms: Some(dur),
                });
                stream.wire_messages.push(ChatMessage::tool_result(
                    item.call.id,
                    Some(item.call.name),
                    feedback.clone(),
                    true,
                ));
            }
        }
        let abort_remaining_plan = self.ai_panel.streams.get(conv_id).is_some_and(|s| {
            s.plan.as_ref().is_some_and(|p| p.steps.len() >= 2) && !s.pending_calls.is_empty()
        });
        if abort_remaining_plan && let Some(stream) = self.ai_panel.streams.get_mut(conv_id) {
            stream.cancel_remaining_requested = true;
        }
        self.ai_process_next_tool_call(conv_id, cx);
        cx.notify();
    }

    /// Redacts and bounds a short tool argument summary for inline cards and persistence.
    fn ai_redacted_summary(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return None;
        }
        let token = self.mcp.token();
        let scrubbed = redact_sensitive_text_with_secret(trimmed, token.as_ref());
        Some(truncate_tool_summary(&scrubbed.text))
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
        let body = self.ai_panel_body(AiSurfaceMode::Modal, chat_max, Some(window), cx);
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

    /// Renders the full-screen Built-in AI workspace (`Destination::Ai`) with a
    /// collapsible Chrome conversation sidebar (prominent new-chat action, global
    /// search, segmented scope filter) beside a single `workspace_inset_sheet` chat
    /// canvas and narrow-viewport overlay drawer fallback (R3, R4).
    pub(super) fn ai_fullscreen_page(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let narrow = window.viewport_size().width < metrics.scale(AI_SIDEBAR_BREAKPOINT);
        let sidebar_visible = !narrow && self.ai_panel.sidebar_open;
        let mode = AiSurfaceMode::Fullscreen {
            sidebar_visible,
            narrow,
        };
        let canvas = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(self.ai_panel_body(mode, px(0.0), Some(window), cx));
        let sheet = super::workspace_inset_sheet(
            canvas,
            !sidebar_visible,
            Some("ai.fullscreen.sheet"),
            metrics,
        );

        let workspace_row = if narrow {
            let overlay_sidebar = self
                .ai_panel
                .sidebar_drawer_open
                .then(|| self.ai_fullscreen_sidebar(true, cx));
            div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .bg(theme::swatch(palette::CHROME))
                .child(sheet)
                .when_some(overlay_sidebar, |row, drawer| {
                    row.child(
                        div()
                            .id("ai.sidebar.drawer.scrim")
                            .debug_selector(|| "ai.sidebar.drawer.scrim".to_owned())
                            .absolute()
                            .inset_0()
                            .occlude()
                            .flex()
                            .bg(theme::scrim())
                            .child(drawer)
                            .child(div().flex_1().h_full().on_any_mouse_down(cx.listener(
                                |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.ai_panel.sidebar_drawer_open = false;
                                    cx.notify();
                                },
                            ))),
                    )
                })
        } else {
            let sidebar = sidebar_visible.then(|| self.ai_fullscreen_sidebar(false, cx));
            div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .bg(theme::swatch(palette::CHROME))
                .children(sidebar)
                .child(sheet)
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::CHROME))
            .debug_selector(|| "ai.fullscreen".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let m = &event.keystroke.modifiers;
                if event.keystroke.key == "f" && m.number_of_modifiers() == 1 && m.secondary() {
                    cx.stop_propagation();
                    this.ai_open_in_chat_find(cx);
                }
            }))
            .child(workspace_row)
    }

    /// The conversations the list shows for `query` under `scope_filter`, newest
    /// first: a title or any message containing the query, ASCII case aside.
    fn ai_sidebar_threads(
        &self,
        query: &str,
        scope_filter: AiScopeFilter,
    ) -> Vec<&shellune_storage::AiConversation> {
        let mut threads: Vec<&shellune_storage::AiConversation> = self
            .ai_history
            .conversations()
            .iter()
            .filter(|conv| {
                let scope = conv.effective_scope();
                let scope_ok = match scope_filter {
                    AiScopeFilter::All => true,
                    AiScopeFilter::Global => scope == "global",
                    AiScopeFilter::Hosts => scope.starts_with("host:"),
                    AiScopeFilter::Sessions => scope.starts_with("session:"),
                };
                if !scope_ok {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                conv.display_title()
                    .is_some_and(|t| contains_ascii_case_insensitive(&t, query))
                    || contains_ascii_case_insensitive(&self.ai_scope_display_label(scope), query)
                    || self.ai_panel.sidebar_matches.contains_key(&conv.id)
            })
            .collect();
        threads.sort_by_key(|a| std::cmp::Reverse(a.updated_unix));
        threads
    }

    /// Human-readable scope label for sidebar rows (resolving host names when saved).
    fn ai_scope_display_label(&self, scope: &str) -> String {
        let strings = copy::ai_for(self.workspace.locale());
        if scope == "global" {
            return strings.scope_badge_global.to_owned();
        }
        if let Some(raw_host) = scope.strip_prefix("host:") {
            if let Some(host_id) = parse_host_id(raw_host)
                && let Some(conn) = self.book.connection(host_id)
            {
                return conn.name().to_owned();
            }
            return strings.scope_hosts.to_owned();
        }
        if scope.starts_with("session:") {
            return strings.scope_badge_session.to_owned();
        }
        copy::ai_ux::ai_ux_for(self.workspace.locale())
            .history_legacy
            .to_owned()
    }

    /// Renders the Built-in AI Assistant session right-side docked panel (`SessionSidePanel::Ai`).
    ///
    /// The panel's tabs and the conversation's own row form one head with one rule
    /// under both, so the panel does not stack two bordered bars; the body below keeps
    /// the panel's even inset. `window` lets the composer show its focus ring (R4).
    pub(super) fn ai_side_panel(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let header = self
            .side_panel_header(super::SessionSidePanel::Ai, cx)
            .border_b_0();
        let conv_id = self.ai_conversation_id();
        let thread_bar = self
            .ai_thread_bar(&conv_id, AiSurfaceMode::SidePanel, cx)
            .px(metrics.scale(spacing::SNUG));

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::SURFACE))
            .track_focus(self.destination_focus(Destination::Ai))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.panel_tab_key(Destination::Ai, event, window, cx);
            }))
            .debug_selector(|| "ai.side_panel".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .debug_selector(|| "ai.side_panel.head".to_owned())
                    .child(header)
                    .child(thread_bar),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .p(metrics.scale(spacing::SNUG))
                    .child(self.ai_panel_body(AiSurfaceMode::SidePanel, px(0.0), Some(window), cx)),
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

    /// The panel's body. `mode` selects full-screen sheet layout, docked side panel, or
    /// modal dialog; `modal_chat_max` bounds only the dialog's transcript.
    fn ai_panel_body(
        &mut self,
        mode: AiSurfaceMode,
        modal_chat_max: gpui::Pixels,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let fills = mode.fills_height();
        let fullscreen = mode.is_fullscreen();
        let narrow = matches!(mode, AiSurfaceMode::Fullscreen { narrow: true, .. });
        let h_pad = metrics.scale(if narrow {
            spacing::SNUG
        } else {
            spacing::LOOSE
        });
        let conv_id = self.ai_conversation_id();
        // Keep composer draft strictly isolated per conversation even after tab switches (R4).
        self.ai_sync_composer_draft(&conv_id, cx);
        let resolved_model = self.ai_resolve_model_for(&conv_id);
        let active_provider = resolved_model.as_ref().map(|r| r.provider.has_api_key());
        let fallback_notice = resolved_model.and_then(|r| r.fallback_notice);
        // Expanded to full screen or docked back, the same conversation keeps the
        // reader's place (R4). The exact placement needs one more frame measured on
        // the new surface; ask for it now so the first scroll is never swallowed by
        // the late correction.
        if self.ai_panel.keep_place_on_surface(&conv_id, mode)
            && let Some(window) = window
        {
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
        self.ai_panel
            .sync_transcript(&conv_id, metrics.scale(AI_FOLLOW_SLACK));
        if self
            .ai_panel
            .history_question
            .as_ref()
            .is_some_and(|q| !self.history_question_current(&conv_id, q))
        {
            self.ai_panel.history_question = None;
        }
        let in_chat_find_query = self.ai_in_chat_find_query(cx);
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
            .when(!fullscreen, |d| d.gap(metrics.scale(spacing::TIGHT)))
            .when(fills, |d| d.h_full().min_h_0())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let m = &event.keystroke.modifiers;
                // Enter the review on its safe answer. Receiving a request must
                // never move typing focus away from the terminal or composer.
                if event.keystroke.key == "tab"
                    && m.shift
                    && m.number_of_modifiers() == 1
                    && this
                        .ai_panel
                        .prompt
                        .as_ref()
                        .is_some_and(|area| area.read(cx).focus_handle().is_focused(window))
                    && let Some(deny) = this
                        .ai_panel
                        .streams
                        .get(&this.ai_conversation_id())
                        .and_then(|s| {
                            s.current_multi_file_approval
                                .as_ref()
                                .map(|batch| &batch.deny_focus)
                                .or_else(|| {
                                    s.current_approval.as_ref().map(|card| &card.deny_focus)
                                })
                        })
                {
                    cx.stop_propagation();
                    window.focus(deny);
                    return;
                }
                if event.keystroke.key == "f" && m.number_of_modifiers() == 1 && m.secondary() {
                    cx.stop_propagation();
                    this.ai_open_in_chat_find(cx);
                }
            }));

        // The side panel draws the conversation's row in its head, beside its tabs.
        if mode != AiSurfaceMode::SidePanel {
            root = root.child(self.ai_thread_bar(&conv_id, mode, cx));
        }

        let mut banners: Vec<Div> = Vec::new();
        let mut find_msg_counts: Vec<usize> = Vec::new();
        let mut find_active_global: Option<usize> = None;
        if self.ai_panel.in_chat_find_open {
            let query_str = in_chat_find_query.as_deref().unwrap_or("");
            if query_str != self.ai_panel.in_chat_find_last_query {
                self.ai_panel.in_chat_find_last_query = query_str.to_owned();
                self.ai_panel.in_chat_find_reveal = !query_str.is_empty();
                self.ai_panel.in_chat_find_active = 0;
            }
            let total_matches: usize = match in_chat_find_query.as_deref() {
                Some(q) => {
                    find_msg_counts = messages.iter().map(|m| ai_find_count(m, q)).collect();
                    find_msg_counts.iter().sum()
                }
                None => 0,
            };
            if total_matches > 0 {
                let active = self.ai_panel.in_chat_find_active % total_matches;
                self.ai_panel.in_chat_find_active = active;
                find_active_global = Some(active);
            } else {
                self.ai_panel.in_chat_find_active = 0;
            }
            banners.push(self.ai_in_chat_find_bar(
                total_matches,
                find_active_global,
                in_chat_find_query.is_some(),
                cx,
            ));
        }
        if let Some((ref target_id, ref rename_field)) = self.ai_panel.renaming_thread
            && target_id == &conv_id
        {
            banners.push(self.ai_thread_rename_bar(rename_field.clone(), cx));
        }
        if let Some(question) = self.ai_panel.history_question.as_ref() {
            banners.push(self.history_question_bar(question, cx));
        }
        if let Some(notice) = fallback_notice {
            banners.push(
                components::callout_frame(Tone::Info, "ai.model_fallback", metrics)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(notice)),
                    )
                    .child(
                        components::compact_button(
                            if self.workspace.locale() == copy::Locale::Chinese {
                                "切换模型"
                            } else {
                                "Switch model"
                            },
                            Variant::Ghost,
                            metrics,
                        )
                        .id("ai.fallback.switch")
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.ai_open_model_picker(window, cx)
                            }),
                        ),
                    ),
            );
        }

        // Active per-session non-high-risk tool allowance pill with one-click Reset (R3).
        let allowed_tools = self.ai_panel.session_allowed_tools_list(&conv_id);
        if !allowed_tools.is_empty() {
            let label = copy::fill(
                strings.approval_session_allowed_note,
                &[("tools", &allowed_tools.join(", "))],
            );
            let revoke_conv = conv_id.clone();
            banners.push(
                components::callout_frame(Tone::Info, "ai.session_allow.banner", metrics)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(label)),
                    )
                    .child(
                        components::compact_button(
                            strings.approval_revoke_session,
                            Variant::Ghost,
                            metrics,
                        )
                        .flex_none()
                        .id("ai.session_allow.reset")
                        .debug_selector(|| "ai.session_allow.reset".to_owned())
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.ai_panel.clear_session_allowed_tools(&revoke_conv);
                                cx.notify();
                            },
                        )),
                    ),
            );
        }

        // Read and write problems of the providers or the local history, each with the
        // way on: read or save again, and the provider settings (R4).
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        if let Some(problem) = self.ai_providers.read_problem() {
            banners.push(self.ai_storage_banner(
                Tone::Danger,
                "ai.providers_read_error",
                format!("{} ({problem})", strings.providers_read_error),
                AiStorageRetry::ProvidersRead,
                true,
                ux,
                cx,
            ));
        }
        if let Some(banner) = self.history_storage_banner(false, cx) {
            banners.push(banner);
        }

        // Vault locked guidance when selected provider requires an encrypted API key (R5).
        if active_provider == Some(true) && self.vault_locked() {
            banners.push(
                components::callout_frame(Tone::Warning, "ai.vault_locked", metrics)
                    .flex_wrap()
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

        if !banners.is_empty() {
            if fullscreen {
                root = root.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .px(h_pad)
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .max_w(metrics.scale(AI_FULLSCREEN_CONTENT_MAX_WIDTH))
                                .min_w_0()
                                .gap(metrics.scale(spacing::TIGHT))
                                .children(banners),
                        ),
                );
            } else {
                root = root.children(banners);
            }
        }

        // Transcript: the panel's main surface. The conversation sits straight on the
        // canvas - no card and no second border - so a reply's Markdown and code get the
        // whole width; it scrolls on its own and follows new text down until the reader
        // scrolls away from its end (R1, R2, R8).
        let slack = metrics.scale(AI_FOLLOW_SLACK);
        // A reply streaming into another conversation is not drawn here (R2).
        let partial = self.ai_panel.partial_for(&conv_id);
        let is_empty_chat = messages.is_empty() && partial.is_none();
        let reveal_match =
            std::mem::take(&mut self.ai_panel.in_chat_find_reveal) && find_active_global.is_some();
        if reveal_match {
            self.ai_panel.follow_bottom = false;
            self.ai_panel.place_anchor = None;
        } else if !is_empty_chat && self.ai_panel.follow_bottom {
            // GPUI consumes the request in prepaint. A reflow, growing prompt
            // or settling tool can move the end without a new chunk of text.
            self.ai_panel.scroll.scroll_to_bottom();
        }
        // The empty page opens at its top: its heading and the line on what is sent
        // come first, and a jump to the end that a new or cleared thread asked for
        // would push them off a short panel (R11). The reader may still scroll it;
        // only the frame a new empty page first appears in starts it over.
        if is_empty_chat {
            if self.ai_panel.empty_page_conversation.as_deref() != Some(conv_id.as_str()) {
                self.ai_panel.empty_page_conversation = Some(conv_id.clone());
                self.ai_panel.scroll = gpui::ScrollHandle::new();
                self.ai_panel.last_scroll_offset = px(0.0);
            }
        } else {
            self.ai_panel.empty_page_conversation = None;
        }
        // Nothing on the empty page is newer than the rest, so it offers no way down.
        let way_down = if is_empty_chat || self.ai_panel.follow_bottom {
            None
        } else {
            self.ai_panel.way_down(&conv_id, slack)
        };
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
            .when(fullscreen, |d| {
                d.items_center().py(metrics.scale(spacing::TIGHT))
            })
            .when(!fullscreen, |d| {
                d.gap(metrics.scale(spacing::SNUG))
                    .py(metrics.scale(spacing::TIGHT))
                    .pr(metrics.scale(spacing::TIGHT))
            })
            .when(fills, |d| d.flex_1().min_h_0().overflow_y_scroll())
            .when(!fills, |d| {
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
                this.ai_panel.note_user_scroll(next, slack);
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
                    .when(fills, |wrap| wrap.flex_1())
                    .when(fullscreen, |wrap| wrap.px(h_pad))
                    .child(self.ai_empty_state(mode, cx))
                    .children(self.ai_failure_notice(&conv_id, cx)),
            );
        } else {
            #[cfg(feature = "ui-capture")]
            {
                self.ai_panel.capture_tail.text.set(None);
                self.ai_panel.capture_tail.actions.set(None);
            }
            let latest_reply = latest_assistant_index(messages);
            let keyboard = self.ai_keyboard_reply();
            let times = ai_times_shown(messages, now_unix(), self.workspace.locale());
            let cutoff_idx = (messages.len() > MAX_HISTORY_TURNS_SENT)
                .then(|| messages.len().saturating_sub(MAX_HISTORY_TURNS_SENT));
            let mut rendered_messages: Vec<Div> = Vec::with_capacity(messages.len() + 2);
            let mut match_offset = 0usize;
            for (idx, msg) in messages.iter().enumerate() {
                let pinned = self.ai_reply_actions_pinned(idx, keyboard, latest_reply);
                let msg_id = self
                    .ai_history
                    .get(&conv_id)
                    .and_then(|c| c.message_id_at(idx))
                    .unwrap_or(idx as u64);
                let msg_matches = find_msg_counts.get(idx).copied().unwrap_or(0);
                let local_active = find_active_global.and_then(|global| {
                    (global >= match_offset && global < match_offset + msg_matches)
                        .then(|| global - match_offset)
                });
                match_offset = match_offset.saturating_add(msg_matches);
                let mut item = self.render_ai_message(
                    idx,
                    msg_id,
                    msg,
                    pinned,
                    keyboard == Some(idx),
                    latest_reply == Some(idx),
                    times.get(idx).copied().unwrap_or(true),
                    in_chat_find_query.as_deref(),
                    local_active,
                    reveal_match && local_active.is_some(),
                    window,
                    cx,
                );
                if cutoff_idx == Some(idx) {
                    let cutoff_text = copy::fill(
                        copy::ai_ux::ai_ux_for(self.workspace.locale()).history_cutoff_hint,
                        &[("limit", &MAX_HISTORY_TURNS_SENT.to_string())],
                    );
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    let compact_busy = self.ai_compact_busy.contains(&conv_id);
                    let streaming_conv = self.ai_panel.is_streaming_conversation(&conv_id);
                    let can_compact = !compact_busy && !streaming_conv;
                    let conv_for_compact = conv_id.clone();
                    item = div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .w_full()
                                .gap(metrics.space(spacing::TIGHT))
                                .debug_selector(|| "ai.history_cutoff".to_owned())
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(components::HAIRLINE_WIDTH))
                                        .bg(theme::swatch(palette::BORDER)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(cutoff_text)),
                                )
                                .child(
                                    components::compact_button(
                                        if compact_busy {
                                            wb.ai_summarize_compact_busy
                                        } else {
                                            wb.ai_summarize_compact_btn
                                        },
                                        Variant::Secondary,
                                        metrics,
                                    )
                                    .id("ai.history_cutoff.compact")
                                    .debug_selector(|| "ai.history_cutoff.compact".to_owned())
                                    .when(!can_compact, |btn| btn.opacity(0.5).cursor_default())
                                    .when(can_compact, |btn| {
                                        btn.on_click(cx.listener(move |this, _, _, cx| {
                                            this.ai_summarize_and_compact(
                                                conv_for_compact.clone(),
                                                cx,
                                            );
                                        }))
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(components::HAIRLINE_WIDTH))
                                        .bg(theme::swatch(palette::BORDER)),
                                ),
                        )
                        .child(item);
                }
                rendered_messages.push(item);
            }
            if let Some(stream) = self.ai_panel.streams.get(&conv_id) {
                rendered_messages.push(self.ai_streaming_bubble(stream, cx));
            }
            // The last turn failed or was stopped: the notice is the transcript's last
            // entry, right under the turn it is about, and scrolls with it (R9).
            if let Some(notice) = self.ai_failure_notice(&conv_id, cx) {
                rendered_messages.push(notice);
            }
            if fullscreen {
                // Keep the reading width on the actual scroll children. A
                // second flex row can measure the text at its minimum width
                // while assigning the block the full width at paint time.
                let column = metrics.scale(AI_FULLSCREEN_CONTENT_MAX_WIDTH);
                lines = lines
                    .gap(metrics.space(spacing::TIGHT))
                    .px((h_pad - px(AI_FRAME_BORDER)).max(px(0.0)))
                    .pt(metrics.space(spacing::BASE))
                    .pb(metrics.scale(spacing::TIGHT))
                    .children(
                        rendered_messages
                            .into_iter()
                            .map(|message| message.flex_none().w(column).min_w_0().max_w_full()),
                    );
            } else {
                lines = lines.children(rendered_messages);
            }
        }
        // The way back to the newest text has a strip of its own under the scrolled
        // text, so it never lies over a reply or a code block's buttons (ADR-2).
        let jump_strip = metrics.compact_control_height();
        // Text scrolled up under the transcript's top edge fades out instead of being
        // cut mid-line, so it reads as more above. Only while there is more above,
        // and the fade takes no pointer (R7).
        let scrolled_down = self.ai_transcript_fades_top();
        let canvas = theme::swatch(match mode {
            AiSurfaceMode::Fullscreen { .. } => super::PAGE_FLOOR,
            AiSurfaceMode::SidePanel => palette::SURFACE,
            AiSurfaceMode::Modal => palette::OVERLAY,
        });
        let top_fade = scrolled_down.then(|| {
            div()
                .debug_selector(|| "ai.transcript.fade".to_owned())
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(metrics.compact_control_height())
                .bg(gpui::linear_gradient(
                    180.0,
                    gpui::linear_color_stop(gpui::Hsla::from(canvas), 0.0),
                    gpui::linear_color_stop(gpui::Hsla::from(canvas).opacity(0.0), 1.0),
                ))
        });
        root = root.child(
            div()
                .debug_selector(|| "ai.transcript".to_owned())
                .relative()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .when(fills, |d| d.flex_1().min_h_0())
                .when(way_down.is_some(), |d| d.pb(jump_strip))
                .child(lines)
                // Dragging the bar moves only the handle; the render-time sync above
                // reads the new offset into following and the unread mark (R2).
                .children(top_fade)
                .child(crate::app::scrollbar::bar(
                    "ai.transcript.scrollbar",
                    self.ai_panel.scroll.clone(),
                ))
                .when_some(way_down, |panel, unread| {
                    panel.child(self.ai_scroll_affordance(unread, cx))
                }),
        );

        // The last attempt could not start (no provider, a locked vault): say so here,
        // over the composer the answer is typed in again.
        if let Some(problem) = self.ai_start_error_banner(&conv_id, cx) {
            if fullscreen {
                root = root.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .px(h_pad)
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .w_full()
                                .max_w(metrics.scale(AI_FULLSCREEN_CONTENT_MAX_WIDTH))
                                .min_w_0()
                                .child(problem),
                        ),
                );
            } else {
                root = root.child(problem);
            }
        }

        // Bottom dock: floating rounded composer card centered to the reading column in
        // full-screen mode (no full-width divider line), with streaming/editing notices.
        let reviewing = self.ai_panel.streams.get(&conv_id).is_some_and(|stream| {
            stream.current_approval.is_some() || stream.current_multi_file_approval.is_some()
        });
        let mut dock_items: Vec<Div> = Vec::new();

        // A reply streaming into another conversation keeps its Stop and its outcome
        // there; offer direct Jump and Stop controls so the user is never stuck (R4).
        if !reviewing && let Some(other) = self.ai_panel.other_active_stream(&conv_id) {
            let other_id = other.conversation_id.clone();
            let other_request = other.request_id;
            let can_jump = self.ai_streaming_jump_target().is_some();
            dock_items.push(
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
                                    move |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        if this.ai_panel.streams.get(&other_id).is_some_and(
                                            |stream| stream.request_id == other_request,
                                        ) {
                                            this.ai_cancel_stream_for(&other_id, cx);
                                        }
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
            dock_items.push(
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

        // Sticky human approval card (single tool OR unified Multi-File Diff Review) pinned
        // directly above the composer outside the scrollable transcript (R6, R7, R11).
        if let Some(batch) = self
            .ai_panel
            .streams
            .get(&conv_id)
            .and_then(|stream| stream.current_multi_file_approval.as_ref())
        {
            dock_items.push(self.ai_multi_file_approval_card(&conv_id, batch, cx));
        } else if let Some(pending) = self
            .ai_panel
            .streams
            .get(&conv_id)
            .and_then(|stream| stream.current_approval.as_ref())
        {
            dock_items.push(self.ai_approval_card(&conv_id, pending, cx));
        }

        dock_items.push(
            self.ai_composer(
                &conv_id,
                active_provider.is_some(),
                mode,
                is_empty_chat || reviewing,
                window,
                cx,
            )
            .flex_none(),
        );

        // With a pending decision, let the preview use the height left
        // after the real composer (including attachments) has been laid out.
        let dock_height = |el: Div| {
            if reviewing {
                el.flex_shrink().min_h_0()
            } else {
                el.flex_none()
            }
        };
        let input = if fullscreen {
            div()
                .debug_selector(|| "ai.input".to_owned())
                .flex()
                .flex_col()
                .map(dock_height)
                .items_center()
                .w_full()
                .min_w_0()
                .px(h_pad)
                .pt(metrics.scale(spacing::TIGHT))
                .pb(metrics.scale(if narrow { spacing::SNUG } else { spacing::BASE }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .map(dock_height)
                        .w_full()
                        .max_w(metrics.scale(AI_FULLSCREEN_CONTENT_MAX_WIDTH))
                        .min_w_0()
                        .gap(metrics.scale(spacing::TIGHT))
                        .children(dock_items),
                )
        } else {
            div()
                .debug_selector(|| "ai.input".to_owned())
                .flex()
                .flex_col()
                .map(dock_height)
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .pt(metrics.scale(spacing::HALF))
                .children(dock_items)
        };

        root.child(input)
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

    /// Compact in-chat find bar highlighting matches across the active conversation (R4).
    fn ai_in_chat_find_bar(
        &self,
        total_matches: usize,
        active_match: Option<usize>,
        has_query: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let count_text = if !has_query {
            String::new()
        } else if total_matches == 0 {
            strings.in_chat_find_none.to_owned()
        } else if let Some(active) = active_match {
            format!("{} / {total_matches}", active + 1)
        } else {
            copy::fill(
                strings.in_chat_find_matches,
                &[("count", &total_matches.to_string())],
            )
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .w_full()
            .min_w_0()
            .debug_selector(|| "ai.find_bar".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let key = &event.keystroke;
                if key.key == "enter"
                    && !key.modifiers.control
                    && !key.modifiers.alt
                    && !key.modifiers.platform
                    && !this
                        .ai_panel
                        .in_chat_find
                        .as_ref()
                        .is_some_and(|field| field.read(cx).is_composing())
                {
                    cx.stop_propagation();
                    this.ai_step_in_chat_find(if key.modifiers.shift { -1 } else { 1 }, cx);
                }
            }));
        if let Some(field) = self.ai_panel.in_chat_find.as_ref() {
            bar = bar.child(
                div()
                    .flex_1()
                    .max_w(metrics.scale(AI_FIND_BAR_MAX_WIDTH))
                    .min_w_0()
                    .debug_selector(|| "ai.find_bar.input".to_owned())
                    .child(field.clone()),
            );
        }
        if !count_text.is_empty() {
            bar = bar.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "ai.find_bar.count".to_owned())
                    .child(SharedString::from(count_text)),
            );
        }
        if total_matches > 0 {
            bar = bar
                .child(
                    components::icon_only_button(Icon::ChevronUp, metrics)
                        .flex_none()
                        .id("ai.find_bar.prev")
                        .debug_selector(|| "ai.find_bar.prev".to_owned())
                        .tooltip(components::tooltip(ux.find_bar_prev))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.ai_step_in_chat_find(-1, cx);
                        })),
                )
                .child(
                    components::icon_only_button(Icon::ChevronDown, metrics)
                        .flex_none()
                        .id("ai.find_bar.next")
                        .debug_selector(|| "ai.find_bar.next".to_owned())
                        .tooltip(components::tooltip(ux.find_bar_next))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.ai_step_in_chat_find(1, cx);
                        })),
                );
        }
        bar.child(
            components::icon_only_button(Icon::Close, metrics)
                .flex_none()
                .id("ai.find_bar.close")
                .debug_selector(|| "ai.find_bar.close".to_owned())
                .tooltip(components::tooltip(ux.find_bar_close))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.ai_close_in_chat_find(cx);
                    this.focus_ai_prompt_pending = true;
                })),
        )
    }

    /// Single-row conversation header: in full-screen mode with an open sidebar, shows
    /// the conversation title (double-click to rename) + optional host badge, conditional
    /// in-chat find and dock controls, and the `⋯` menu without duplicating the sidebar's
    /// thread list or `+ New conversation` button. When the sidebar is hidden/collapsed or
    /// in SidePanel/Modal mode, keeps the compact thread switcher and `+` button (R2, R4, R6).
    fn ai_thread_bar(&self, conv_id: &str, mode: AiSurfaceMode, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::shared_for(locale);
        let scope = self.ai_scope_for_conversation(conv_id);
        let stored_active = self.ai_history.get(conv_id);
        let active_title = stored_active
            .and_then(shellune_storage::AiConversation::display_title)
            .unwrap_or_else(|| strings.new_chat.to_owned());
        let has_stored_thread = stored_active.is_some();
        let busy = self.history_change_busy(conv_id);
        let has_messages = stored_active.is_some_and(|conv| !conv.messages.is_empty());

        let mut more = Vec::new();
        if !mode.is_fullscreen() {
            more.push((
                PickerItem::new("ai.more.find", strings.in_chat_find_open)
                    .icon(Icon::Search)
                    .group(strings.conversation_group)
                    .enabled(has_messages),
                AiMoreAction::FindInChat,
            ));
        }
        more.push((
            PickerItem::new("ai.export.markdown", strings.export_markdown)
                .icon(Icon::Download)
                .group(strings.conversation_group)
                .enabled(has_messages),
            AiMoreAction::ExportMarkdown,
        ));
        if self.notes_enabled {
            more.push((
                PickerItem::new("ai.export.note", strings.export_as_note)
                    .icon(Icon::File)
                    .group(strings.conversation_group)
                    .enabled(has_messages),
                AiMoreAction::ExportAsNote,
            ));
        }
        more.extend([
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
                    .enabled(has_stored_thread && !busy),
                AiMoreAction::Delete,
            ),
            (
                PickerItem::new(
                    "ai.clear_chat",
                    if self.ai_panel.is_streaming_conversation(conv_id) {
                        copy::ai_ux::ai_ux_for(locale).history_stop_clear
                    } else {
                        strings.clear_chat
                    },
                )
                .icon(if self.ai_panel.is_streaming_conversation(conv_id) {
                    Icon::Stop
                } else {
                    Icon::Close
                })
                .group(strings.conversation_group)
                .enabled(has_messages && self.can_clear_history(conv_id)),
                AiMoreAction::Clear,
            ),
            (
                PickerItem::new("ai.more.send_on_enter", strings.send_on_enter_toggle)
                    .group(strings.assistant_group)
                    .wrapping()
                    .chosen(self.ai_send_on_enter),
                AiMoreAction::SendOnEnter,
            ),
            (
                PickerItem::new("ai.more.settings", strings.provider_settings)
                    .icon(Icon::Settings)
                    .group(strings.assistant_group),
                AiMoreAction::Settings,
            ),
        ]);
        if has_messages || self.ai_panel.is_streaming_conversation(conv_id) {
            more.push((
                PickerItem::new(
                    "ai.more.context",
                    copy::ai_ux::ai_ux_for(self.workspace.locale()).usage_title,
                )
                .group(strings.assistant_group),
                AiMoreAction::Inspector(AiInspectorKind::Usage),
            ));
        }
        if !self.ext_mcp.library.servers().is_empty() {
            more.push((
                PickerItem::new(
                    "ai.more.external",
                    copy::workbench_ux::workbench_ux_for(self.workspace.locale())
                        .ai_ext_mcp_popover_title,
                )
                .icon(Icon::Plug)
                .group(strings.assistant_group),
                AiMoreAction::Inspector(AiInspectorKind::ExternalMcp),
            ));
        }
        let (more_items, more_actions): (Vec<PickerItem>, Vec<AiMoreAction>) =
            more.into_iter().unzip();
        let more_count = more_items.len();

        let more_button = self
            .panel_menu_stop(
                components::icon_only_button(Icon::More, metrics).id("ai.more"),
                move |this, window, cx| {
                    this.toggle_picker(PickerKind::AiMore, more_count, window, cx);
                },
                cx,
            )
            .debug_selector(|| "ai.more".to_owned())
            .tooltip(components::tooltip(strings.conversation_actions));
        let new_button = self
            .panel_stop(components::icon_only_button(Icon::Plus, metrics).id("ai.thread.new"))
            .debug_selector(|| "ai.thread.new".to_owned())
            .tooltip(components::tooltip(strings.new_chat))
            .on_click(cx.listener(|this, _event, _window, cx| {
                let _ = this.ai_new_thread(cx);
            }));
        let more_popover = self.picker_popover(
            PickerKind::AiMore,
            more_items,
            move |this, index, window, cx| match more_actions.get(index) {
                Some(AiMoreAction::FindInChat) => this.ai_open_in_chat_find(cx),
                Some(AiMoreAction::ExportMarkdown) => this.ai_export_conversation_markdown(cx),
                Some(AiMoreAction::ExportAsNote) => this.ai_export_conversation_as_note(cx),
                Some(AiMoreAction::Rename) => this.ai_start_rename_thread(cx),
                Some(AiMoreAction::Delete) => {
                    this.ask_history_question(AiHistoryAction::Delete, cx)
                }
                Some(AiMoreAction::Clear) => this.ask_history_question(AiHistoryAction::Clear, cx),
                Some(AiMoreAction::SendOnEnter) => {
                    this.set_ai_send_on_enter(!this.ai_send_on_enter, cx);
                }
                Some(AiMoreAction::Settings) => this.open_ai_provider_settings(cx),
                Some(AiMoreAction::Inspector(kind)) => this.ai_open_inspector(*kind, window, cx),
                None => {}
            },
            cx,
        );

        let inline_thread_picker = mode.shows_inline_thread_switcher().then(|| {
            let threads = self.ai_history.threads_for_scope(&scope);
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
            div()
                .id("ai.thread.select_wrap")
                .flex_1()
                .min_w_0()
                .tooltip(components::tooltip(strings.thread_picker_hint))
                .child(self.panel_select(
                    PickerKind::AiThread,
                    "ai.thread.trigger",
                    active_title.clone(),
                    thread_count_badge,
                    items,
                    move |this, index, _window, cx| {
                        if let Some(target_id) = thread_ids.get(index) {
                            this.ai_select_thread(target_id.clone(), cx);
                        }
                    },
                    cx,
                ))
        });

        match mode {
            AiSurfaceMode::Fullscreen {
                sidebar_visible,
                narrow,
            } => {
                let show_expand =
                    !sidebar_visible && !(narrow && self.ai_panel.sidebar_drawer_open);
                let expand_button = show_expand.then(|| {
                    // Pressed, it takes the keyboard from the composer: the narrow drawer
                    // covers it.
                    self.monitor_stop(
                        components::icon_only_button(Icon::Sidebar, metrics)
                            .flex_none()
                            .id("ai.fullscreen.sidebar.toggle"),
                    )
                    .debug_selector(|| "ai.fullscreen.sidebar.toggle".to_owned())
                    .tooltip(components::tooltip(strings.sidebar_expand))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if narrow {
                            this.ai_panel.sidebar_drawer_open = true;
                        } else {
                            this.ai_panel.sidebar_open = true;
                        }
                        cx.notify();
                    }))
                });

                let host_badge = scope.starts_with("host:").then(|| {
                    let label = self.ai_scope_display_label(&scope);
                    div()
                        .flex()
                        .min_w_0()
                        .max_w(relative(0.32))
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HALF))
                        .rounded_full()
                        .bg(theme::swatch(palette::SURFACE_SELECTED))
                        .debug_selector(|| "ai.thread.host_badge".to_owned())
                        .child(
                            icons::icon(
                                Icon::Server,
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            )
                            .flex_none(),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(SharedString::from(label)),
                        )
                });

                let title_slot = if let Some(picker) = inline_thread_picker {
                    picker
                } else {
                    div()
                        .id("ai.thread.title")
                        .debug_selector(|| "ai.thread.title".to_owned())
                        .flex_shrink()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.emphasis_size())
                        .font_weight(metrics.title_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .when(has_stored_thread, |title| {
                            title
                                .cursor_pointer()
                                .tooltip(components::tooltip(format!(
                                    "{}\n{}",
                                    active_title, strings.rename_thread_hint
                                )))
                                .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                                    if event.click_count() >= 2 {
                                        this.ai_start_rename_thread(cx);
                                    }
                                }))
                        })
                        .child(SharedString::from(active_title))
                };

                let can_dock = self.can_dock_to_side_panel();
                let dock_button = can_dock.then(|| {
                    self.panel_stop(
                        components::icon_only_button(Icon::SplitRight, metrics)
                            .flex_none()
                            .id("ai.fullscreen.dock"),
                    )
                    .debug_selector(|| "ai.fullscreen.dock".to_owned())
                    .tooltip(components::tooltip(shared.dock_side_panel))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.ai_keep_conversation_for_dock();
                        this.dock_fullscreen_to_side_panel(super::SessionSidePanel::Ai, window, cx);
                    }))
                });

                let find = (has_messages || self.ai_panel.in_chat_find_open).then(|| {
                    let active = self.ai_panel.in_chat_find_open;
                    let hint = if active {
                        copy::ai_ux::ai_ux_for(locale).find_bar_close.to_owned()
                    } else {
                        format!(
                            "{}  {}",
                            strings.in_chat_find_open,
                            self.secondary_key_label("f")
                        )
                    };
                    self.panel_stop(
                        components::toggle_icon_button(Icon::Search, active, metrics)
                            .id("ai.fullscreen.find"),
                    )
                    .debug_selector(|| "ai.fullscreen.find".to_owned())
                    .tooltip(components::tooltip(hint))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.ai_panel.in_chat_find_open {
                            this.ai_close_in_chat_find(cx);
                            this.focus_ai_prompt_pending = true;
                        } else {
                            this.ai_open_in_chat_find(cx);
                        }
                    }))
                });
                let inline_new = mode.shows_inline_thread_switcher().then_some(new_button);

                let trailing = div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(metrics.compact_control_height())
                    .gap(metrics.scale(spacing::HALF))
                    .children(inline_new)
                    .children(find)
                    .child(more_button)
                    .children(dock_button)
                    .children(more_popover);

                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(if narrow {
                        spacing::SNUG
                    } else {
                        spacing::LOOSE
                    }))
                    .py(metrics.scale(spacing::TIGHT))
                    .border_b_1()
                    .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                    .debug_selector(|| "ai.thread_bar".to_owned())
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .children(expand_button)
                            .child(title_slot)
                            .children(host_badge),
                    )
                    .child(trailing)
            }
            AiSurfaceMode::SidePanel | AiSurfaceMode::Modal => {
                let trailing = div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(metrics.compact_control_height())
                    .gap(metrics.scale(spacing::HALF))
                    .child(new_button)
                    .child(more_button)
                    .children(more_popover);

                // In the side panel the row shares the panel's head and its one rule;
                // the dialog keeps a rule of its own under it.
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .pb(metrics.scale(spacing::TIGHT))
                    .when(mode == AiSurfaceMode::Modal, |bar| {
                        bar.border_b_1()
                            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                    })
                    .debug_selector(|| "ai.thread_bar".to_owned())
                    .children(inline_thread_picker)
                    .child(trailing)
            }
        }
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

    /// The composer card's bottom row: `+ Attach`, high-contrast Pure Chat / Assistant
    /// mode pill, searchable provider-grouped model drop-down, and Send (or Stop) on the right (R2, R3, R4).
    fn ai_composer_bar(
        &self,
        conversation: &str,
        mode: AiSurfaceMode,
        action_button: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let assistant_mode = self.ai_assistant_mode_for(conversation);
        // A narrow docked panel keeps Send in view: the mode switch shows only its
        // icon (its tooltip names the mode) and the token count moves into the model's
        // tooltip (R4).
        let compact = self.ai_composer_compact(mode);
        // Compact token usage & live context-window budget meter beside Send/Stop (R5).
        let usage_indicator = self.ai_usage_indicator(conversation);
        let meter = self.ai_usage_button(conversation, usage_indicator.as_ref(), mode, compact, cx);

        let (mode_icon, mode_label, ink) = if assistant_mode {
            (
                Icon::Terminal,
                strings.mode_assistant,
                palette::ACCENT_ON_TINT,
            )
        } else {
            (
                Icon::Sparkle,
                strings.mode_pure_chat,
                palette::TEXT_SECONDARY,
            )
        };
        let mode_button = div()
            .id("ai.mode.toggle")
            .debug_selector(|| "ai.mode.toggle".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .h(metrics.compact_control_height())
            .when(compact, |b| b.w(metrics.compact_control_height()))
            .when(!compact, |b| b.px(metrics.space(spacing::NARROW)))
            .rounded(metrics.radius_small())
            .text_size(metrics.caption_size())
            .font_weight(metrics.medium_weight())
            .text_color(theme::swatch(ink))
            .bg(theme::swatch(if assistant_mode {
                palette::ACCENT_TINT
            } else {
                palette::SURFACE_SELECTED
            }))
            .cursor_pointer()
            .tab_stop(true)
            .focusable()
            .focus(|s| s.bg(theme::swatch(palette::SURFACE_PRESSED)))
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(self.ai_mode_tooltip(assistant_mode)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.ai_set_assistant_mode(!assistant_mode, cx);
            }))
            .child(
                icons::icon(mode_icon, metrics.small_icon_size(), theme::swatch(ink)).flex_none(),
            )
            .when(!compact, |b| {
                b.child(div().whitespace_nowrap().child(mode_label))
            });

        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(if mode.is_fullscreen() {
                spacing::TIGHT
            } else {
                spacing::NARROW
            }))
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.space(spacing::TIGHT))
            .debug_selector(|| "ai.toolbar".to_owned())
            .child(self.ai_attach_button(cx))
            .child(mode_button)
            .children(self.ai_ext_mcp_status_button(
                conversation,
                !mode.is_fullscreen()
                    || matches!(mode, AiSurfaceMode::Fullscreen { narrow: true, .. }),
                cx,
            ));

        if self.ai_providers.providers().is_empty() {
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
                            |this, _event, window, cx| {
                                this.open_chat_models(true, window, cx);
                            },
                        )),
                    ),
            );
        } else {
            let resolved = self.ai_resolve_model_for(conversation);
            let selected_pid = resolved.as_ref().map(|r| r.provider.id());
            let selected_model = resolved.as_ref().map(|r| r.model.clone());
            let label = selected_model
                .as_deref()
                .unwrap_or(copy::shared_for(locale).select_placeholder)
                .to_owned();
            let multiple = self.ai_providers.providers().len() > 1;
            let model_detail = resolved
                .as_ref()
                .filter(|_| multiple)
                .map(|r| SharedString::from(self.ai_provider_label(r.provider)));
            let model_tooltip = resolved.as_ref().map(|r| {
                let model = self.ai_model_label(r);
                match usage_indicator.as_ref().filter(|_| compact) {
                    Some((_, usage)) => SharedString::from(copy::fill(
                        copy::ai_ux::ai_ux_for(locale).model_with_usage,
                        &[("model", &model), ("usage", usage)],
                    )),
                    None => SharedString::from(model),
                }
            });

            // A catalog belongs to one opening. Reuse its strings while typing or scrolling.
            let (items, targets) = self
                .open_picker
                .as_ref()
                .filter(|_| self.picker_is_open(PickerKind::AiProvider))
                .map(|picker| {
                    let catalog = picker.model_catalog.get_or_init(|| {
                        let mut items: Vec<PickerItem> = Vec::new();
                        let mut targets: Vec<(AiProviderId, String)> = Vec::new();

                        for provider in self.ai_providers.providers() {
                            let all_models = provider.all_models();
                            let source = self.ai_provider_label(provider);

                            for (m_idx, model_name) in all_models.into_iter().enumerate() {
                                let pick_idx = targets.len();
                                let is_chosen = selected_pid == Some(provider.id())
                                    && selected_model.as_deref() == Some(model_name.as_str());
                                let mut item = PickerItem::new(
                                    format!("ai.provider.pick.{pick_idx}"),
                                    model_name.clone(),
                                )
                                .tooltip(format!("{model_name} · {source}"))
                                .chosen(is_chosen);
                                if multiple {
                                    item = item.detail(source.clone());
                                } else {
                                    item = item.search_alias(provider.name().to_owned());
                                }
                                if m_idx == 0
                                    && self.ai_providers.default_provider_id()
                                        == Some(provider.id())
                                {
                                    item = item.badge(strings.model_default_badge, Tone::Neutral);
                                }
                                items.push(item);
                                targets.push((provider.id(), model_name));
                            }
                        }

                        ModelCatalog {
                            items: Rc::new(items),
                            targets: Rc::new(targets),
                        }
                    });
                    (catalog.items.clone(), catalog.targets.clone())
                })
                .unwrap_or_default();
            bar = bar.child(
                div()
                    .flex_shrink()
                    .min_w_0()
                    .max_w(relative(AI_MODEL_SHARE))
                    .child(self.select_control_styled(
                        PickerKind::AiProvider,
                        "ai.provider.trigger",
                        label,
                        model_detail,
                        true,
                        components::TriggerShape {
                            quiet: true,
                            shrink: components::TriggerShrink::DetailFirst,
                            parts: None,
                        },
                        model_tooltip,
                        items,
                        move |this, index, _window, cx| {
                            if let Some((pid, model)) = targets.get(index) {
                                this.ai_select_provider_and_model(*pid, model.clone(), cx);
                            }
                        },
                        cx,
                    )),
            );
        }
        bar.child(div().flex_1().min_w_0())
            .children(meter)
            .child(div().flex().flex_none().items_center().child(action_button))
    }

    /// Computes live context-window budget against the selected provider/model window capacity (R5).
    ///
    /// While streaming, reflects the active in-flight wire context (plus the single latest round's
    /// provider usage, never cumulative multi-round sums). When idle, reflects the messages that
    /// will be sent on the next turn plus pending composer prompt and attached chips.
    pub(crate) fn ai_context_budget_for(&self, conversation: &str, cx: &App) -> AiContextBudget {
        if let Some(stream) = self.ai_panel.streams.get(conversation) {
            let window_tokens = stream
                .provider
                .effective_context_window_tokens(Some(&stream.model_name))
                .max(1);
            let tool_count = self
                .ai_tool_specs_for_conversation(conversation, stream.assistant_mode)
                .len();
            let est_tokens = estimate_wire_context_tokens(
                &stream.system_prompt,
                &stream.wire_messages,
                tool_count,
            )
            .saturating_add(estimate_tokens(&stream.round_partial));
            let used_tokens = stream
                .last_round_usage
                .map_or(est_tokens, |u| est_tokens.max(u.total_tokens));
            let percent = used_tokens.saturating_mul(100) / window_tokens;
            return AiContextBudget {
                used_tokens,
                window_tokens,
                percent: percent.min(999),
            };
        }
        let prompt_text = self
            .ai_panel
            .prompt
            .as_ref()
            .map(|area| area.read(cx).text())
            .unwrap_or("");
        let window_tokens = self.ai_resolve_model_for(conversation).map_or(
            DEFAULT_AI_CONTEXT_WINDOW_TOKENS,
            |resolved| {
                resolved
                    .provider
                    .effective_context_window_tokens(Some(&resolved.model))
            },
        );
        ai_context_budget_estimate(
            self.ai_history.get(conversation),
            prompt_text,
            &self.ai_panel.context,
            self.ai_redact_context(),
            window_tokens,
        )
    }

    /// The composer's token count for `conversation` and its tooltip, which says
    /// whether the provider reported the usage or it is estimated from the text (R10).
    fn ai_usage_indicator(&self, conversation: &str) -> Option<(String, String)> {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let conv = self.ai_history.get(conversation)?;
        if conv.messages.is_empty() {
            return None;
        }
        let mut reported_in = 0u64;
        let mut reported_out = 0u64;
        let mut reported_total = 0u64;
        let mut reported_turns = 0usize;
        let mut latest_usage: Option<AiStoredUsage> = None;
        for m in &conv.messages {
            if let Some(u) = m.usage {
                reported_turns += 1;
                latest_usage = Some(u);
                reported_in = reported_in.saturating_add(u.input_units);
                reported_out = reported_out.saturating_add(u.output_units);
                reported_total = reported_total.saturating_add(u.total_units);
            }
        }
        if reported_turns > 0 && reported_total > 0 {
            let compact = format_compact_tokens(reported_total, false);
            let detail = copy::fill(
                strings.usage_badge,
                &[
                    ("total", &reported_total.to_string()),
                    ("input", &reported_in.to_string()),
                    ("output", &reported_out.to_string()),
                ],
            );
            let ux = copy::ai_ux::ai_ux_for(locale);
            let detail = if reported_turns > 1
                && let Some(last) = latest_usage
            {
                copy::fill(
                    ux.usage_latest_hint,
                    &[
                        ("in_latest", &last.input_units.to_string()),
                        ("out_latest", &last.output_units.to_string()),
                        ("detail", &detail),
                    ],
                )
            } else {
                copy::fill(ux.usage_reported_hint, &[("detail", &detail)])
            };
            Some((compact, detail))
        } else {
            let est: u64 = conv
                .messages
                .iter()
                .map(|m| estimate_tokens(&m.content))
                .sum();
            (est > 0).then(|| {
                let detail = copy::fill(strings.usage_estimated, &[("total", &est.to_string())]);
                (
                    format_compact_tokens(est, true),
                    copy::fill(
                        copy::ai_ux::ai_ux_for(locale).usage_estimated_hint,
                        &[("detail", &detail)],
                    ),
                )
            })
        }
    }

    /// Whether the composer's bottom row is drawn compact: in a docked side panel
    /// narrower than [`AI_COMPOSER_COMPACT_WIDTH`], where the mode's name and the token
    /// count would push Send out of the row (R4).
    fn ai_composer_compact(&self, mode: AiSurfaceMode) -> bool {
        mode == AiSurfaceMode::SidePanel
            && self.right_dock_tool_width(crate::app::workbench::DockTool::Ai)
                < self.metrics().scale(AI_COMPOSER_COMPACT_WIDTH)
    }

    /// Whether the transcript is scrolled down from its top, so the text above its top
    /// edge fades out there (R7).
    fn ai_transcript_fades_top(&self) -> bool {
        self.ai_panel.scroll.offset().y < -px(AI_SCROLL_ROUNDING)
    }

    /// The mode switch's tooltip: the mode in force, and what each mode does (R10).
    fn ai_mode_tooltip(&self, assistant_mode: bool) -> String {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let mode = if assistant_mode {
            strings.mode_assistant
        } else {
            strings.mode_pure_chat
        };
        copy::fill(copy::ai_ux::ai_ux_for(locale).mode_hint, &[("mode", mode)])
    }

    /// The active terminal the empty page may suggest about: only while the AI sits
    /// beside it, never when the terminal is merely open somewhere else (R11).
    fn ai_empty_terminal_pane(&self) -> Option<&Entity<TerminalPane>> {
        self.active_pane()
            .filter(|_| self.shows_terminal(self.workspace.destination()))
    }

    /// The newest command of that terminal that exited non-zero, as the block, its
    /// exit code, its first command line and the pane's directory (R11).
    fn ai_latest_failed_block(
        &self,
        cx: &App,
    ) -> Option<(CommandBlockId, i32, String, Option<String>)> {
        let pane = self.ai_empty_terminal_pane()?.read(cx);
        let cwd = pane.directory();
        let (_, blocks) = pane.recent_command_blocks(10);
        blocks.rev().find_map(|block| match block.status {
            BlockStatus::Exited(code) if code != 0 => {
                let preview = block
                    .command
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("")
                    .to_owned();
                (!preview.is_empty()).then_some((block.id, code, preview, cwd.clone()))
            }
            _ => None,
        })
    }

    /// Puts `prompt` in the composer unless something is typed there already, and gives
    /// the composer the keyboard. A suggestion prepares a question; it never sends (R11).
    fn ai_prefill_prompt(&mut self, prompt: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.clone() {
            if area.read(cx).text().trim().is_empty() {
                area.update(cx, |area, cx| area.replace_all(prompt, cx));
            }
            window.focus(area.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Prepare a question only after output was explicitly attached.
    fn ai_prepare_recent_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_attach_recent_terminal_output(cx);
        let attached = self
            .ai_panel
            .context
            .chips()
            .iter()
            .any(|chip| matches!(chip, ContextChip::RecentTerminalOutput { .. }));
        if attached {
            let prompt = copy::ai_ux::ai_ux_for(self.workspace.locale()).recent_output_prompt;
            self.ai_prefill_prompt(prompt, window, cx);
        }
    }

    /// One side of an opened tool call, its input or its result: a caption with a Copy
    /// button, over the redacted text on the one surface the call draws (R4). `part`
    /// names it in the selectors: `{prefix}.{part}` and `{prefix}.{part}.copy`.
    fn ai_tool_io_section(
        &self,
        prefix: &str,
        part: &'static str,
        label: &'static str,
        copy_hint: &'static str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let shared = copy::shared_for(self.workspace.locale());
        let body_id = format!("{prefix}.{part}");
        let copy_selector = format!("{prefix}.{part}.copy");
        let copy_key = SharedString::from(copy_selector.clone());
        let copied = self.is_copied_feedback(copy_key.as_ref());
        let copy_id = copy_selector.clone();
        let copied_text = text.to_owned();
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(label),
                    )
                    .child(
                        if copied {
                            components::done_icon_button(metrics)
                        } else {
                            components::icon_only_button(Icon::Copy, metrics)
                        }
                        .flex_none()
                        .id(SharedString::from(copy_id))
                        .debug_selector(move || copy_selector.clone())
                        .tooltip(components::tooltip(if copied {
                            shared.copied_short
                        } else {
                            copy_hint
                        }))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.copy_text_with_feedback(
                                    copied_text.clone(),
                                    copy_key.clone(),
                                    cx,
                                );
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(body_id))
                    .w_full()
                    .min_w_0()
                    .max_h(metrics.scale(AI_TOOL_SUMMARY_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .p(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(palette::CANVAS))
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .whitespace_normal()
                    .child(SharedString::from(text.to_owned())),
            )
    }

    /// The reply still arriving, drawn as the assistant's message is drawn (with fixed
    /// thinking toggle/scroll, live collapsible tool cards, and inline approval card, R3, R4).
    fn ai_streaming_bubble(&self, stream: &AiStreamState, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let thinking_only = !stream.thinking.trim().is_empty() && stream.partial.trim().is_empty();
        // A pending decision blocks the tool. A previous running label may
        // still be present when the approval or a subsequent file arrives.
        let awaiting =
            stream.current_approval.is_some() || stream.current_multi_file_approval.is_some();
        let status_label = if awaiting {
            strings.approval_title.to_owned()
        } else if let Some(ref tool) = stream.running_tool {
            copy::fill(
                strings.tool_running,
                &[("tool", activity::tool_label(tool, locale))],
            )
        } else if let Some(ref tool) = stream.streaming_tool_name {
            let size = crate::app::monitor::format_bytes(stream.streaming_tool_bytes as u64);
            copy::fill(
                ux.tool_preparing,
                &[
                    ("tool", activity::tool_label(tool, locale)),
                    ("size", &size),
                ],
            )
        } else if thinking_only {
            strings.thinking_progress.to_owned()
        } else {
            strings.streaming.to_owned()
        };
        let step_tag = (stream.step_count > 0).then(|| {
            copy::fill(
                ux.tool_step_badge,
                &[
                    (
                        "step",
                        &stream.step_count.min(AI_MAX_TOOL_STEPS).to_string(),
                    ),
                    ("max", &AI_MAX_TOOL_STEPS.to_string()),
                ],
            )
        });
        // Keep the metadata in the same order and scale as a finished answer.
        // A long model identifier must never push the live status off screen.
        let status_color = theme::swatch(if awaiting {
            palette::WARNING
        } else {
            palette::ACCENT_ON_TINT
        });
        let mut bubble = ai_bubble(true, metrics)
            .debug_selector(|| "ai.streaming".to_owned())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .min_h(metrics.compact_control_height())
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(
                        div()
                            .id("ai.streaming.status")
                            .debug_selector(|| "ai.streaming.status".to_owned())
                            .flex()
                            .items_center()
                            .min_w_0()
                            .max_w_full()
                            .gap(metrics.space(spacing::NARROW))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .tooltip(components::tooltip(status_label.clone()))
                            .child(
                                icons::icon(Icon::Sparkle, metrics.icon_size(), status_color)
                                    .flex_none(),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(components::line_text(status_label)),
                            ),
                    )
                    .child(
                        div()
                            .id("ai.streaming.model")
                            .min_w_0()
                            .max_w(relative(0.45))
                            .truncate()
                            .tooltip(components::tooltip(stream.model_name.clone()))
                            .child(components::line_text(stream.model_name.clone())),
                    )
                    .when_some(step_tag, |row, tag| {
                        row.child(
                            div()
                                .whitespace_nowrap()
                                .flex_none()
                                .debug_selector(|| "ai.streaming.step".to_owned())
                                .child(tag),
                        )
                    })
                    .when(!awaiting, |row| {
                        row.child(components::loading_indicator(metrics))
                    }),
            );
        if !stream.thinking.trim().is_empty() {
            let expanded = stream.is_thinking_expanded();
            let chevron = if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let conv_for_toggle = stream.conversation_id.clone();
            let mut disclosure = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                // Inside a reply the thought sets itself apart with a thin rule on
                // its left, not a framed card of its own (R4).
                .pl(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .border_l_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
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
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if let Some(active) = this.ai_panel.streams.get_mut(&conv_for_toggle) {
                                active.toggle_thinking_expanded();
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
                        .id("ai.stream.thinking.scroll")
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(AI_THINKING_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(stream.thinking.clone())),
                );
            }
            bubble = bubble.child(disclosure);
        }
        bubble = bubble.children(self.ai_live_activity(stream, cx));
        // Approval UI is rendered sticky in `ai_panel_body` above the composer (R11).
        if !stream.partial.trim().is_empty() {
            let blocks = stream.parsed_partial();
            // Code written so far can be copied at once; Insert and Run wait for the
            // finished reply, whose blocks carry them (R4).
            let options = self.markdown_options("ai.stream", cx).with_copy_only_code();
            let body = render_markdown(&blocks, &options, metrics).flex_none();
            #[cfg(feature = "ui-capture")]
            let body = {
                let tail = self.ai_panel.capture_tail.clone();
                body.on_children_prepainted(move |bounds, _, _| {
                    tail.text.set(bounds.last().copied())
                })
            };
            bubble = bubble.child(body);
        }
        ai_bubble_row(true).child(bubble)
    }

    /// The banner over the composer of `conversation` when its last attempt could not
    /// start: no provider, a locked vault. A turn that was sent and failed is told in
    /// the transcript instead ([`Self::ai_failure_notice`]).
    ///
    /// It offers the ways on: Retry sends what is still in the composer again, and
    /// the provider settings are one press away (R4).
    fn ai_start_error_banner(&self, conversation: &str, cx: &mut Context<Self>) -> Option<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let error = self.ai_panel.start_error_for(conversation)?;
        Some(
            components::callout_frame(Tone::Danger, "ai.error", metrics)
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(SharedString::from(error.to_owned())),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .child(
                            components::icon_label_button_sized(
                                Icon::Refresh,
                                strings.retry,
                                Variant::Secondary,
                                ButtonSize::Compact,
                                metrics,
                            )
                            .flex_none()
                            .id("ai.start_error.retry")
                            .debug_selector(|| "ai.start_error.retry".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.ai_send_prompt(cx);
                                },
                            )),
                        )
                        .child(
                            components::compact_button(ux.open_settings, Variant::Ghost, metrics)
                                .flex_none()
                                .id("ai.start_error.settings")
                                .debug_selector(|| "ai.start_error.settings".to_owned())
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.open_ai_provider_settings(cx);
                                })),
                        ),
                ),
        )
    }

    fn history_storage_banner(&self, settings: bool, cx: &mut Context<Self>) -> Option<Div> {
        let locale = self.workspace.locale();
        let ux = copy::ai_ux::ai_ux_for(locale);
        let (id, message, action, reason) = if let Some(problem) = self.ai_history.read_problem() {
            (
                if settings {
                    "settings.ai.history_read_error"
                } else {
                    "ai.history_read_error"
                },
                copy::ai_for(locale).history_read_error,
                AiStorageRetry::HistoryRead,
                problem,
            )
        } else {
            (
                if settings {
                    "settings.ai.history_write_error"
                } else {
                    "ai.history_write_error"
                },
                ux.history_unsaved,
                AiStorageRetry::HistoryWrite,
                self.ai_history.write_problem()?,
            )
        };
        Some(
            self.ai_storage_banner(Tone::Warning, id, message.to_owned(), action, false, ux, cx)
                .child(
                    components::icon_only_button(Icon::Info, self.metrics())
                        .id(SharedString::from(format!("{id}.reason")))
                        .cursor_default()
                        .tooltip(components::tooltip(reason.to_owned())),
                ),
        )
    }

    /// A banner over the conversation about a file the AI keeps - its providers or
    /// its local history - that could not be read or saved, with Retry (read or save
    /// it again) and, for the providers, the provider settings (R4).
    #[allow(clippy::too_many_arguments)]
    fn ai_storage_banner(
        &self,
        tone: Tone,
        selector: &'static str,
        message: String,
        retry: AiStorageRetry,
        offer_settings: bool,
        ux: &'static copy::ai_ux::AiUxStrings,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let retry_selector = format!("{selector}.retry");
        let retry_id = retry_selector.clone();
        let settings_selector = format!("{selector}.settings");
        let settings_id = settings_selector.clone();
        components::callout_frame(tone, selector, metrics)
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .whitespace_normal()
                    .child(SharedString::from(message)),
            )
            .child(
                components::icon_label_button_sized(
                    Icon::Refresh,
                    ux.storage_retry,
                    Variant::Secondary,
                    ButtonSize::Compact,
                    metrics,
                )
                .flex_none()
                .id(SharedString::from(retry_id))
                .debug_selector(move || retry_selector.clone())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.ai_retry_storage(retry, cx);
                })),
            )
            .when(offer_settings, |banner| {
                banner.child(
                    components::compact_button(ux.open_settings, Variant::Ghost, metrics)
                        .flex_none()
                        .id(SharedString::from(settings_id))
                        .debug_selector(move || settings_selector.clone())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.open_ai_provider_settings(cx);
                        })),
                )
            })
    }

    /// Reads or saves an AI file again after it failed, as its banner's Retry asks.
    /// A provider book that becomes readable again is offered to every conversation
    /// at once; a failure that remains keeps its banner, with the latest reason (R4).
    pub(super) fn ai_retry_storage(&mut self, retry: AiStorageRetry, cx: &mut Context<Self>) {
        let fixed = match retry {
            AiStorageRetry::ProvidersRead => self.ai_providers.reload_after_read_problem(),
            AiStorageRetry::HistoryRead => {
                let current = self.ai_conversation_id();
                let scope = self.ai_scope_for_conversation(&current);
                let keep_current = self.ai_history.get(&current).is_some()
                    || (self.ai_panel.draft_conversation.as_deref() == Some(current.as_str())
                        && (!self.ai_panel.context.is_empty()
                            || self
                                .ai_panel
                                .prompt
                                .as_ref()
                                .is_some_and(|area| !area.read(cx).text().is_empty())));
                let fixed = self.ai_history.reload_after_read_problem();
                if fixed && keep_current {
                    if self.ai_history.get(&current).is_none() {
                        self.ai_panel.draft_threads.insert(current.clone());
                    }
                    self.ai_panel.active_threads.insert(scope, current);
                }
                fixed
            }
            AiStorageRetry::HistoryWrite => self.ai_history.retry_write(),
        };
        if fixed && retry == AiStorageRetry::ProvidersRead {
            let conversation = self.ai_conversation_id();
            self.ai_panel.clear_start_error_for(&conversation);
        }
        cx.notify();
    }

    /// The notice after the last turn of `conversation` when it failed or was stopped,
    /// drawn as the transcript's last entry (R9): an icon and a short reason by kind,
    /// the redacted error one press away, and the ways on - Retry (and "Switch to Pure
    /// Chat & Retry" when the model rejected tool calling), another model, and the
    /// provider's settings. Only the latest failure is kept, so only it is shown. A
    /// start error is shown over the composer instead.
    fn ai_failure_notice(&self, conversation: &str, cx: &mut Context<Self>) -> Option<Div> {
        if self.ai_panel.start_error_for(conversation).is_some() {
            return None;
        }
        let last = self.ai_panel.retry_for(conversation)?;
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let unsupported_tools = last.unsupported_tools;
        let failure = last.failure.clone();
        let failed = failure.is_some();
        let (tone, selector) = match (&failure, unsupported_tools) {
            (Some(_), false) => (Tone::Danger, "ai.error"),
            (Some(_), true) => (Tone::Warning, "ai.error"),
            (None, _) => (Tone::Info, "ai.stopped"),
        };
        let reason = match (&failure, unsupported_tools) {
            (Some(_), true) => strings.tools_unsupported_hint.to_owned(),
            (Some(_), false) => last
                .failure_kind
                .unwrap_or(AiFailureKind::Other)
                .reason(locale),
            (None, _) => strings.stopped_notice.to_owned(),
        };
        let details_open = failed && self.ai_panel.failure_details_open.contains(conversation);
        let provider = failed
            .then(|| self.ai_resolve_model_for(conversation))
            .flatten()
            .map(|resolved| resolved.provider.id());
        let toggle_conversation = conversation.to_owned();

        let reason = div()
            .flex_1()
            .min_w_0()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .whitespace_normal()
            .debug_selector(|| "ai.failure.reason".to_owned())
            .child(SharedString::from(reason));

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "ai.failure.actions".to_owned())
            .when(unsupported_tools, |row| {
                row.child(
                    components::compact_button(
                        strings.switch_pure_and_retry,
                        Variant::Primary,
                        metrics,
                    )
                    .flex_none()
                    .id("ai.retry_pure_chat")
                    .debug_selector(|| "ai.retry_pure_chat".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_switch_pure_chat_and_retry(cx);
                    })),
                )
            })
            .child(
                components::icon_label_button_sized(
                    Icon::Refresh,
                    strings.retry,
                    if unsupported_tools {
                        Variant::Secondary
                    } else {
                        Variant::Primary
                    },
                    ButtonSize::Compact,
                    metrics,
                )
                .flex_none()
                .id("ai.retry")
                .debug_selector(|| "ai.retry".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.ai_retry_last(cx);
                })),
            )
            .when(failed, |row| {
                row.child(
                    components::compact_button(ux.failure_change_model, Variant::Ghost, metrics)
                        .flex_none()
                        .id("ai.failure.change_model")
                        .debug_selector(|| "ai.failure.change_model".to_owned())
                        .on_click(cx.listener(|this, _event, window, cx| {
                            cx.stop_propagation();
                            this.ai_open_model_picker(window, cx);
                        })),
                )
            })
            .when_some(provider, |row, provider| {
                row.child(
                    components::compact_button(
                        ux.failure_provider_settings,
                        Variant::Ghost,
                        metrics,
                    )
                    .flex_none()
                    .id("ai.failure.provider_settings")
                    .debug_selector(|| "ai.failure.provider_settings".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_ai_provider_settings(cx);
                        this.open_edit_ai_provider(provider, cx);
                    })),
                )
            })
            .when(failed, |row| {
                row.child(
                    components::icon_label_button_sized(
                        if details_open {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        if details_open {
                            ux.failure_details_hide
                        } else {
                            ux.failure_details_show
                        },
                        Variant::Ghost,
                        ButtonSize::Compact,
                        metrics,
                    )
                    .flex_none()
                    .id("ai.failure.details")
                    .debug_selector(|| "ai.failure.details".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let open = &mut this.ai_panel.failure_details_open;
                        if !open.remove(&toggle_conversation) {
                            open.insert(toggle_conversation.clone());
                        }
                        cx.notify();
                    })),
                )
            });

        let detail = failure.filter(|_| details_open).map(|failure| {
            div()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .bg(theme::swatch(palette::CANVAS))
                .font_family(crate::app::terminal::monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .whitespace_normal()
                .debug_selector(|| "ai.failure.detail".to_owned())
                .child(SharedString::from(failure))
        });

        // The icon and the reason share the first line; the actions and the details take
        // a whole line each under them.
        Some(
            components::callout_frame(tone, selector, metrics)
                .flex_wrap()
                .child(reason)
                .child(actions)
                .children(detail),
        )
    }

    /// Opens the composer's model drop-down, as the failure notice's "Change model"
    /// does: the list hangs under the model button over the composer (R9).
    fn ai_open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .ai_providers
            .providers()
            .iter()
            .map(|provider| provider.models().len() + 1)
            .sum();
        if !self.picker_is_open(PickerKind::AiProvider) {
            self.toggle_picker(PickerKind::AiProvider, count, window, cx);
        }
    }

    /// The prompt, `/` slash command popover, Send or Stop, and the live send-key
    /// hints. Stop belongs to the conversation the reply streams into; elsewhere
    /// Send says it waits (R2, R4, R6).
    fn ai_composer(
        &self,
        conversation: &str,
        has_provider: bool,
        mode: AiSurfaceMode,
        hide_quick_attach: bool,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let has_text = self
            .ai_panel
            .prompt
            .as_ref()
            .is_some_and(|area| !area.read(cx).text().trim().is_empty());
        let prompt_focused = window.is_some_and(|w| {
            self.ai_panel
                .prompt
                .as_ref()
                .is_some_and(|area| area.read(cx).focus_handle().is_focused(w))
        });
        let can_overlay = self.palette.is_none()
            && if mode == AiSurfaceMode::Modal {
                !self.dialog_over_pickers_open(cx)
            } else {
                !self.has_blocking_modal(cx)
            };
        let suggestions = (can_overlay && (prompt_focused || window.is_none()))
            .then(|| self.ai_suggestions(cx))
            .flatten();

        let streaming_here = self.ai_panel.is_streaming_conversation(conversation);
        let action_button = if streaming_here {
            components::variant_icon_button(
                Icon::Stop,
                Variant::Danger,
                ControlState::Resting,
                metrics,
            )
            .rounded_full()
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
                .rounded_full()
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

        let hover_border = theme::faded(theme::swatch(palette::TEXT_MUTED), 0.7);
        let mut card = div()
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .rounded(px(radius::XLARGE))
            .border_1()
            .border_color(if prompt_focused {
                theme::swatch(palette::FOCUS_RING)
            } else {
                theme::swatch(palette::BORDER_STRONG)
            })
            .bg(theme::swatch(palette::CARD))
            .when(prompt_focused, |card| {
                card.elevation(Elevation::Raised)
                    .debug_selector(|| "ai.composer.focused".to_owned())
            })
            .when(!prompt_focused, |card| {
                card.hover(move |style| style.border_color(hover_border))
            })
            .children(self.ai_context_chips_section(cx))
            .when(!hide_quick_attach, |card| {
                card.children(self.ai_quick_attach_strip(cx))
            });
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            card = card.child(
                div()
                    .debug_selector(|| "ai.composer.input".to_owned())
                    .flex_shrink()
                    .min_h(metrics.scale(if mode.is_fullscreen() {
                        AI_COMPOSER_FULL_MIN_HEIGHT
                    } else {
                        AI_COMPOSER_MIN_HEIGHT
                    }))
                    .overflow_hidden()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::HAIRLINE))
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, cx| {
                            if let Some(area) = this.ai_panel.prompt.as_ref() {
                                window.focus(area.read(cx).focus_handle());
                                cx.notify();
                            }
                        }),
                    )
                    .child(area.clone()),
            );
        }
        if streaming_here && (has_text || !self.ai_panel.context.is_empty()) {
            let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
            card = card.child(
                div()
                    .debug_selector(|| "ai.draft.pending".to_owned())
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::SNUG))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .child(if mode.is_fullscreen() {
                        ux.drafting
                    } else {
                        ux.drafting_compact
                    }),
            );
        }
        card = card.child(
            self.ai_composer_bar(conversation, mode, action_button, cx)
                .flex_none(),
        );

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "ai.composer".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.open_picker_kind().is_some()
                    || !this
                        .ai_panel
                        .prompt
                        .as_ref()
                        .is_some_and(|area| area.read(cx).focus_handle().is_focused(window))
                {
                    return;
                }
                if this
                    .ai_panel
                    .prompt
                    .as_ref()
                    .is_some_and(|area| area.read(cx).is_composing())
                {
                    return;
                }
                let modifiers = &event.keystroke.modifiers;
                if modifiers.number_of_modifiers() == 0
                    && this.ai_suggestion_key(&event.keystroke.key, window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                if (event.keystroke.key == "tab" && modifiers.number_of_modifiers() == 0)
                    || (event.keystroke.key == "down"
                        && modifiers.alt
                        && modifiers.number_of_modifiers() == 1)
                {
                    let count = this
                        .ai_providers
                        .providers()
                        .iter()
                        .map(|provider| provider.all_models().len())
                        .sum();
                    if count > 0 {
                        this.toggle_picker(PickerKind::AiProvider, count, window, cx);
                        cx.stop_propagation();
                        return;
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
            .when(
                can_overlay
                    && suggestions.is_none()
                    && self.open_picker_kind().is_none()
                    && self.ai_panel.inspector.is_none(),
                |dock| dock.children(self.ai_chip_preview(cx)),
            )
            .children(self.ai_composer_inspector(conversation, cx))
            .children(suggestions)
            .child(card)
    }

    /// Explicit user-clicked `+ Terminal` and `+ Last error` quick-attach chips in the AI
    /// composer (R8, R10: strictly explicit, redacted & previewable — zero implicit scrollback).
    fn ai_quick_attach_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let has_active_terminal =
            self.active_pane().is_some() && self.shows_terminal(self.workspace.destination());
        if !has_active_terminal {
            return None;
        }
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let has_failed_block = self.ai_latest_failed_block(cx).is_some();

        let mut row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "ai.quick_attach.row".to_owned())
            .child(
                components::compact_button(wb.ai_quick_attach_terminal, Variant::Ghost, metrics)
                    .id("ai.quick_attach.terminal")
                    .debug_selector(|| "ai.quick_attach.terminal".to_owned())
                    .tooltip(components::tooltip(wb.ai_quick_attach_terminal_tip))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ai_attach_recent_terminal_output(cx);
                    })),
            );
        if has_failed_block {
            row = row.child(
                components::compact_button(
                    wb.ai_quick_attach_last_error,
                    Variant::Secondary,
                    metrics,
                )
                .id("ai.quick_attach.last_error")
                .debug_selector(|| "ai.quick_attach.last_error".to_owned())
                .tooltip(components::tooltip(wb.ai_quick_attach_last_error_tip))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ai_attach_latest_failed_block(cx);
                })),
            );
        }
        Some(row)
    }

    /// Why Send cannot send now, or `None` when it can (concurrent streams in other
    /// conversations do NOT block sending here, R4).
    fn ai_send_blocked(
        &self,
        conversation: &str,
        has_provider: bool,
        has_text: bool,
    ) -> Option<&'static str> {
        let strings = copy::ai_for(self.workspace.locale());
        if self.ai_panel.is_streaming_conversation(conversation) {
            Some(strings.streaming)
        } else if self.ai_compact_busy.contains(conversation) {
            Some(
                copy::workbench_ux::workbench_ux_for(self.workspace.locale())
                    .ai_summarize_compact_busy,
            )
        } else if !self.ai_panel.incoming_files.is_empty() {
            Some(copy::ai_ux::ai_ux_for(self.workspace.locale()).wait_files)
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

    #[allow(clippy::too_many_arguments)]
    fn render_ai_message(
        &self,
        idx: usize,
        msg_id: u64,
        msg: &AiHistoryMessage,
        always_show_actions: bool,
        keyboard_on: bool,
        is_last_reply: bool,
        show_time: bool,
        find_query: Option<&str>,
        active_find_match: Option<usize>,
        reveal_match: bool,
        window: Option<&Window>,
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
        // A time the message before already said is not said again; the full local
        // date and time of every message is one hover away on its header (R7).
        let timestamp = (msg.created_unix > 0 && show_time)
            .then(|| copy::relative_time(msg.created_unix, now_unix(), locale));
        let stamp = ai_message_stamp(msg, locale).map(SharedString::from);
        let conv_id = self.ai_conversation_id();
        let streaming_here = self.ai_panel.is_streaming_conversation(&conv_id);
        let can_edit = !is_assistant && !streaming_here;
        let model_tag = is_assistant
            .then(|| msg.model.clone())
            .flatten()
            .filter(|m| !m.trim().is_empty());
        let usage_tag = is_assistant.then_some(msg.usage).flatten().map(|u| {
            (
                format!("{} tokens", format_compact_tokens(u.total_units, false)),
                copy::fill(
                    strings.usage_badge,
                    &[
                        ("total", &u.total_units.to_string()),
                        ("input", &u.input_units.to_string()),
                        ("output", &u.output_units.to_string()),
                    ],
                ),
            )
        });

        let header = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .when(is_assistant, |row| row.w_full())
            .min_w_0()
            .min_h(metrics.compact_control_height())
            .gap(metrics.scale(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .when(!is_assistant, |row| row.justify_end())
            .child(
                div()
                    .id(("ai.msg.role", idx))
                    .debug_selector(move || format!("ai.msg.{idx}.role"))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::NARROW))
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(is_assistant, |role| {
                        role.child(icons::icon(
                            Icon::Sparkle,
                            metrics.icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                    })
                    .when(!is_assistant && !always_show_actions, |role| {
                        role.opacity(0.0)
                            .group_hover(group.clone(), |style| style.opacity(1.0))
                    })
                    .when_some(stamp.clone(), |role, stamp| {
                        role.tooltip(components::tooltip(stamp))
                    })
                    .child(role_label),
            )
            .when_some(model_tag, |row, model| {
                row.child(
                    div()
                        .id(("ai.msg.model", idx))
                        .min_w_0()
                        .max_w(relative(0.46))
                        .truncate()
                        .tooltip(components::tooltip(model.clone()))
                        .debug_selector(move || format!("ai.msg.{idx}.model"))
                        .child(components::line_text(model)),
                )
            })
            .when_some(usage_tag, |row, (label, detail)| {
                row.child(
                    div()
                        .id(("ai.msg.usage", idx))
                        .flex_none()
                        .whitespace_nowrap()
                        .tooltip(components::tooltip(detail))
                        .debug_selector(move || format!("ai.msg.{idx}.usage"))
                        .child(SharedString::from(label)),
                )
            })
            .when(msg.cancelled, |row| {
                row.child(components::chip(
                    strings.cancelled_badge,
                    Tone::Warning,
                    metrics,
                ))
            })
            .when(!is_assistant, |row| {
                let copy_key = SharedString::from(format!("ai.msg.{idx}.copy"));
                let is_copied = self.is_copied_feedback(copy_key.as_ref());
                let copied = content.clone();
                let menu_kind = PickerKind::AiUserMessage(idx);
                let (menu_items, menu_actions) = if self.picker_is_open(menu_kind) {
                    self.ai_user_menu_items(idx)
                } else {
                    (Vec::new(), Vec::new())
                };
                let menu = self.picker_popover(
                    menu_kind,
                    menu_items,
                    move |this, index, window, cx| {
                        if let Some(&action) = menu_actions.get(index) {
                            this.ai_user_menu_pick(idx, action, window, cx);
                        }
                    },
                    cx,
                );
                // Like a reply's, a question's Edit and Copy wait for the pointer or the
                // keyboard, so a long conversation is not a column of buttons (R7).
                row.child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .debug_selector(move || format!("ai.msg.{idx}.actions"))
                        .when(!always_show_actions, |tools| {
                            tools
                                .opacity(0.0)
                                .group_hover(group.clone(), |style| style.opacity(1.0))
                        })
                        .children(menu)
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
            })
            .when_some(timestamp, |row, ts| {
                row.child(
                    div()
                        .id(("ai.msg.time", idx))
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || format!("ai.msg.{idx}.time"))
                        .when_some(stamp.clone(), |time, stamp| {
                            time.tooltip(components::tooltip(stamp))
                        })
                        .child(SharedString::from(ts)),
                )
            });

        let mut bubble =
            ai_bubble(is_assistant, metrics).debug_selector(move || format!("ai.msg.{idx}"));

        if !is_assistant {
            if let Some(window) = window
                && msg.context_labels.is_empty()
                && let Some(width) = question_width(window, &content, metrics)
            {
                bubble = bubble.max_w(width);
            }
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
            if !content.trim().is_empty() {
                let mut user_md_opts = MarkdownOptions::new(format!("ai.msg.{idx}"), locale)
                    .with_selection(self.markdown_selection.clone());
                if let Some(q) = find_query {
                    user_md_opts = user_md_opts
                        .with_find_query(Some(SharedString::from(q.to_owned())), active_find_match);
                }
                if reveal_match {
                    user_md_opts = user_md_opts.with_find_scroll(self.ai_panel.scroll.clone());
                }
                bubble = bubble.child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.body_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(selectable_plain_text(
                            format!("ai.msg.{idx}.text"),
                            content.as_ref(),
                            &user_md_opts,
                        )),
                );
            }
            let bubble = bubble.when(keyboard_on, |bubble| {
                bubble
                    .border_color(theme::swatch(palette::FOCUS_RING))
                    .child(ai_keyboard_mark(idx))
            });
            // Place the question controls in the free space beside a short
            // question. For longer text the toolbar gets its own line so it
            // never covers a selection or steals width from the bubble.
            return ai_bubble_row(false)
                .group(group)
                .flex_wrap()
                .items_center()
                .gap_x(metrics.space(spacing::TIGHT))
                .child(header)
                .child(bubble.relative());
        }
        // Keep the latest actions beside the end of the answer. Earlier answers
        // share their metadata row with their actions so a hidden toolbar leaves
        // no extra blank line between two short exchanges.
        let actions = self.ai_reply_actions(
            idx,
            content.clone(),
            !msg.cancelled && !streaming_here && !self.ai_compact_busy.contains(&conv_id),
            always_show_actions,
            cx,
        );
        let (header, footer) = if is_last_reply {
            #[cfg(feature = "ui-capture")]
            let actions = {
                let tail = self.ai_panel.capture_tail.clone();
                actions.on_children_prepainted(move |bounds, _, _| {
                    tail.actions.set(bounds.first().copied())
                })
            };
            (header, Some(actions.mt(metrics.space(spacing::HALF))))
        } else {
            (header.child(actions.ml_auto()), None)
        };
        bubble = bubble.group(group).child(header);

        // Collapsible scrollable thought process block keyed by stable (conv_id, msg_id) (R4).
        if let Some(thinking_text) = self
            .ai_panel
            .turn_thinking
            .get(&(conv_id.clone(), msg_id))
            .cloned()
            .or_else(|| msg.thinking.clone())
        {
            let expanded = self
                .ai_panel
                .thinking_expanded
                .get(&(conv_id.clone(), msg_id))
                .copied()
                .unwrap_or(false);
            let chevron = if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let toggle_conv = conv_id.clone();
            let mut disclosure = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                // Inside a reply the thought sets itself apart with a thin rule on
                // its left, not a framed card of its own (R4).
                .pl(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .border_l_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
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
                            let key = (toggle_conv.clone(), msg_id);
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
                        .id(("ai.msg.thinking.scroll", idx))
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(AI_THINKING_MAX_HEIGHT))
                        .overflow_y_scroll()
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

        bubble = bubble.children(self.ai_saved_activity(&conv_id, idx, msg_id, msg, cx));

        // The reply as Markdown with Copy, Insert, Run, Save-to-Snippet, and Save-to-Note (R4, R6).
        let blocks = parse_markdown_cached(&content);
        let mut actions =
            self.markdown_code_actions_for(SharedString::from(format!("ai.msg.{idx}")), cx);
        actions.allow_save_snippet = true;
        actions.allow_save_note = self.notes_enabled;
        let toolbar = self.ai_code_toolbar(idx, cx);
        let mut options = self
            .markdown_options(format!("ai.msg.{idx}"), cx)
            .with_table_actions(Self::table_handler(cx))
            .with_actions(actions)
            .with_labeled_code_toolbar(toolbar);
        if let Some(q) = find_query {
            options =
                options.with_find_query(Some(SharedString::from(q.to_owned())), active_find_match);
        }
        if reveal_match {
            options = options.with_find_scroll(self.ai_panel.scroll.clone());
        }
        let body = render_markdown(&blocks, &options, metrics).flex_none();
        #[cfg(feature = "ui-capture")]
        let body = body.when(is_last_reply && !streaming_here, |body| {
            let tail = self.ai_panel.capture_tail.clone();
            body.on_children_prepainted(move |bounds, _, _| tail.text.set(bounds.last().copied()))
        });
        bubble = bubble.child(body);

        // Truncation banner + one-click Continue generating action when finish_reason was non-normal (R2).
        if let Some(trunc_text) = match msg.finish_reason.as_deref() {
            Some("length") => Some(strings.truncated_length),
            Some("content_filter") => Some(strings.truncated_filter),
            _ => None,
        } {
            let can_continue = is_last_reply && !streaming_here;
            bubble = bubble.child(
                components::banner(Tone::Warning, metrics)
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(move || format!("ai.msg.{idx}.truncated"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(trunc_text),
                    )
                    .when(can_continue, |b| {
                        b.child(
                            components::compact_button(
                                strings.continue_generating,
                                Variant::Primary,
                                metrics,
                            )
                            .flex_none()
                            .id(("ai.msg.continue", idx))
                            .debug_selector(move || format!("ai.msg.{idx}.continue"))
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.ai_continue_truncated(cx);
                                },
                            )),
                        )
                    }),
            );
        }

        bubble = bubble.children(footer);
        ai_bubble_row(true).child(bubble.relative().when(keyboard_on, |bubble| {
            bubble.child(
                ai_keyboard_mark(idx)
                    .w(metrics.scale(spacing::HALF))
                    .h_full()
                    .left(-metrics.scale(spacing::NARROW))
                    .rounded_full()
                    .bg(theme::swatch(palette::FOCUS_RING)),
            )
        }))
    }

    /// Show the current answer's toolbar, plus any message in keyboard or menu use.
    fn ai_reply_actions_pinned(
        &self,
        idx: usize,
        keyboard: Option<usize>,
        latest_reply: Option<usize>,
    ) -> bool {
        latest_reply == Some(idx)
            || keyboard == Some(idx)
            || self.picker_is_open(PickerKind::AiSaveNote(idx))
            || self.picker_is_open(PickerKind::AiReplyActions(idx))
            || self.picker_is_open(PickerKind::AiUserMessage(idx))
    }

    /// Every message of the conversation on screen, questions and replies, by index:
    /// the stops of ↑/↓ in the transcript (R7).
    fn ai_message_indices(&self) -> Vec<usize> {
        let conv_id = self.ai_conversation_id();
        self.ai_history
            .get(&conv_id)
            .map(|conv| (0..conv.messages.len()).collect())
            .unwrap_or_default()
    }

    /// Whether message `idx` of the conversation on screen is a question.
    fn ai_message_is_user(&self, idx: usize) -> bool {
        let conv_id = self.ai_conversation_id();
        self.ai_history
            .get(&conv_id)
            .and_then(|conv| conv.messages.get(idx))
            .is_some_and(|msg| msg.role == AiMessageRole::User)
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

    /// The message the keyboard is on: the one it moved to, else the last reply, else
    /// the last message. Only while the transcript has the keys.
    fn ai_keyboard_reply(&self) -> Option<usize> {
        if !self.ai_panel.transcript_has_keys {
            return None;
        }
        let messages = self.ai_message_indices();
        self.ai_keyboard_reply_in(&messages)
            .or_else(|| self.ai_keyboard_home(&messages))
    }

    /// Where the keyboard lands in the transcript before it moves: the last reply,
    /// else the last message.
    fn ai_keyboard_home(&self, messages: &[usize]) -> Option<usize> {
        self.ai_reply_indices()
            .last()
            .copied()
            .or_else(|| messages.last().copied())
    }

    /// The message the keyboard moved to, if it is one of `replies` of the
    /// conversation on screen; a message chosen in another conversation is not.
    fn ai_keyboard_reply_in(&self, replies: &[usize]) -> Option<usize> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .keyboard_reply
            .as_ref()
            .filter(|(conversation, idx)| *conversation == conv_id && replies.contains(idx))
            .map(|(_, idx)| *idx)
    }

    /// The keys the transcript answers for its messages: ↑/↓ move between questions
    /// and replies alike, and Enter opens every action of the one the keyboard is on -
    /// a question's edit and copy, a reply's own and its code blocks'. Returns whether
    /// the key was used (R7).
    fn ai_transcript_reply_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let replies = self.ai_message_indices();
        let Some(home) = self.ai_keyboard_home(&replies) else {
            return false;
        };
        let current = self.ai_keyboard_reply_in(&replies).unwrap_or(home);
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
                // The transcript's children are its messages, in order, on the side
                // panel and the full page alike; the message reached starts at the
                // top of the view, so its start is always read first (R4).
                self.ai_panel.follow_bottom = false;
                self.ai_panel.place_anchor = None;
                self.ai_panel.scroll.scroll_to_top_of_item(target);
                cx.notify();
                true
            }
            "enter" => {
                self.ai_panel.keyboard_reply = Some((conv_id, current));
                if self.ai_message_is_user(current) {
                    let count = self.ai_user_menu_items(current).0.len();
                    self.toggle_picker(PickerKind::AiUserMessage(current), count, window, cx);
                } else {
                    let count = self.ai_reply_menu_items(current, cx).0.len();
                    self.toggle_picker(PickerKind::AiReplyActions(current), count, window, cx);
                }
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
            .h(metrics.hit_target())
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
                        .tooltip(components::tooltip(
                            self.regenerate_label(&self.ai_conversation_id(), idx),
                        ))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.request_regeneration(idx, cx);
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
                    .wrapping()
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
        let conv_id = self.ai_conversation_id();
        let busy = self.history_change_busy(&conv_id);
        let cancelled = self
            .ai_history
            .get(&conv_id)
            .and_then(|conv| conv.messages.get(idx))
            .is_some_and(|msg| msg.cancelled);
        if !busy && !cancelled {
            items.push(
                PickerItem::new(
                    format!("ai.msg.{idx}.menu.regenerate"),
                    self.regenerate_label(&conv_id, idx),
                )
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
                (
                    "save_snippet",
                    Icon::Star,
                    strings.code_save_snippet,
                    CodeAction::SaveSnippet,
                    true,
                ),
                (
                    "save_note",
                    Icon::File,
                    strings.code_save_note,
                    CodeAction::SaveNote,
                    self.notes_enabled,
                ),
            ] {
                if matches!(action, CodeAction::SaveNote) && !self.notes_enabled {
                    continue;
                }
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
            AiReplyAction::Regenerate => self.request_regeneration(idx, cx),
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

    /// The rows of question `idx`'s keyboard menu: edit and resend - unavailable while
    /// the conversation is replying, saying why - and copy (R7).
    fn ai_user_menu_items(&self, idx: usize) -> (Vec<PickerItem>, Vec<AiUserAction>) {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let streaming = self
            .ai_panel
            .is_streaming_conversation(&self.ai_conversation_id());
        let edit = PickerItem::new(format!("ai.msg.{idx}.menu.edit"), strings.edit_and_resend)
            .icon(Icon::Pencil)
            .group(ux.user_menu_group)
            .enabled(!streaming);
        let items = vec![
            if streaming {
                edit.detail(ux.user_menu_edit_busy)
            } else {
                edit
            },
            PickerItem::new(format!("ai.msg.{idx}.menu.copy"), strings.copy_message)
                .icon(Icon::Copy)
                .group(ux.user_menu_group),
        ];
        (items, vec![AiUserAction::Edit, AiUserAction::Copy])
    }

    /// Does what a row of question `idx`'s keyboard menu says.
    fn ai_user_menu_pick(
        &mut self,
        idx: usize,
        action: AiUserAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            AiUserAction::Edit => self.ai_start_edit_turn(idx, window, cx),
            AiUserAction::Copy => {
                if let Some(content) = self.ai_reply_text(idx) {
                    self.copy_text_with_feedback(content, format!("ai.msg.{idx}.copy"), cx);
                }
            }
        }
    }

    /// The rows of the More menu of code block `block` in reply `idx`: save it as a
    /// snippet, and as a note when notes are on (R8).
    fn ai_code_more_items(&self, idx: usize, block: usize) -> (Vec<PickerItem>, Vec<CodeAction>) {
        let strings = copy::ai_for(self.workspace.locale());
        let mut items = vec![
            PickerItem::new(
                format!("ai.msg.{idx}.code.save_snippet.{block}"),
                strings.code_save_snippet,
            )
            .icon(Icon::Star),
        ];
        let mut actions = vec![CodeAction::SaveSnippet];
        if self.notes_enabled {
            items.push(
                PickerItem::new(
                    format!("ai.msg.{idx}.code.save_note.{block}"),
                    strings.code_save_note,
                )
                .icon(Icon::File),
            );
            actions.push(CodeAction::SaveNote);
        }
        (items, actions)
    }

    /// The labelled code toolbar of reply `idx` (R8): Insert and Run name the terminal
    /// they reach, and the saves wait in each block's More menu.
    fn ai_code_toolbar(
        &self,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> crate::app::markdown::LabeledCodeToolbar {
        let open_block = match self.open_picker_kind() {
            Some(PickerKind::AiCodeMore(message, block)) if message == idx => Some(block),
            _ => None,
        };
        let open_more = open_block.and_then(|block| {
            let (items, actions) = self.ai_code_more_items(idx, block);
            let menu = self.picker_popover(
                PickerKind::AiCodeMore(idx, block),
                items,
                move |this, index, window, cx| {
                    if let Some(&action) = actions.get(index) {
                        this.ai_reply_menu_pick(
                            idx,
                            AiReplyAction::Code(action, block),
                            window,
                            cx,
                        );
                    }
                },
                cx,
            )?;
            Some((block, Rc::new(std::cell::RefCell::new(Some(menu)))))
        });
        let view = cx.entity().downgrade();
        crate::app::markdown::LabeledCodeToolbar {
            target: self.ai_code_target(cx),
            on_more: Rc::new(move |block, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    let count = view.ai_code_more_items(idx, block).0.len();
                    view.toggle_picker(PickerKind::AiCodeMore(idx, block), count, window, cx);
                });
            }),
            open_more,
        }
    }

    /// The name of the terminal a code block's Insert and Run reach: the tab of the
    /// active pane, by the name the user or the app gave it - never a program's own
    /// title, which a program could set to anything (R8).
    fn ai_code_target(&self, cx: &App) -> Option<SharedString> {
        if !self.ai_code_terminal_live(cx) {
            return None;
        }
        self.active
            .map(|id| self.tab_trusted_title(id))
            .filter(|name| !name.trim().is_empty())
            .map(SharedString::from)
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
                self.settings_pending_reveal.set(false);
                self.settings_pending_reveal_item.set(None);
                self.ai_inline_focus_pending = Some(self.ai_leave_actions[0].clone());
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
            AiProviderLeaveIntent::Cancel => {
                self.close_ai_provider_editor(cx);
                if self.chat_models.is_some() {
                    self.return_from_chat_models(cx);
                } else if let Some(window) = window {
                    self.focus_settings_control("settings.ai.add", window, cx);
                }
            }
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
            &editor.model_filter,
            &editor.custom_model_input,
            &editor.max_output_limit,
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
            editor.cancel_requests();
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
        if let Some(editor) = self.ai_provider_editor.as_ref() {
            let focus = self
                .ai_provider_last_focus
                .clone()
                .unwrap_or_else(|| editor.name.read(cx).focus_handle().clone());
            self.ai_provider_reveal_field.set(true);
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

    /// Keep the chat, unsent attachments and per-thread selection mounted
    /// while the same provider form used by Settings edits the configuration.
    pub(super) fn open_chat_models(
        &mut self,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_picker(window, cx);
        self.chat_models = Some(gpui::ScrollHandle::new());
        if add || self.ai_providers.providers().is_empty() {
            self.open_new_ai_provider(cx);
        } else if self.ai_providers.providers().len() == 1 {
            self.open_edit_ai_provider(self.ai_providers.providers()[0].id(), cx);
        } else {
            window.focus(&self.root_focus);
        }
        cx.notify();
    }

    fn return_from_chat_models(&mut self, cx: &mut Context<Self>) {
        if self.chat_models.take().is_some() {
            self.return_to_models = true;
            self.ai_panel.manage_providers = false;
            self.ai_provider_delete = None;
            self.ai_inline_focus_pending = None;
            cx.notify();
        }
    }

    pub(super) fn restore_model_selector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(area) = self.ai_panel.prompt.as_ref() {
            window.focus(area.read(cx).focus_handle());
            if !self.ai_providers.providers().is_empty() {
                self.ai_open_model_picker(window, cx);
            }
        }
    }

    pub(super) fn leave_chat_models(&mut self, cx: &mut Context<Self>) {
        if self.request_ai_provider_editor_leave(AiProviderLeaveIntent::Cancel, cx) {
            self.close_ai_provider_editor(cx);
            self.return_from_chat_models(cx);
        }
    }

    pub(super) fn chat_models_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let scroll = self.chat_models.as_ref()?;
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let title = match (zh, self.ai_provider_editor.as_ref().map(|e| e.id.is_some())) {
            (true, Some(false)) => "添加提供商",
            (true, Some(true)) => "编辑提供商与模型",
            (true, None) => "提供商与模型",
            (false, Some(false)) => "Add provider",
            (false, Some(true)) => "Edit provider and models",
            (false, None) => "Providers and models",
        };
        let (header, subtitle) = self.modal_header(
            Some(Icon::Sparkle),
            title.to_owned(),
            None,
            "ai.models.close",
            cx,
            Self::leave_chat_models,
        );
        let body = self
            .settings_ai_providers_page(cx)
            .px(self.metrics().space(spacing::LOOSE))
            .pb(self.metrics().space(spacing::BASE))
            .flex_none()
            .into_any_element();
        Some(self.modal_with(
            window,
            "ai.models",
            AI_PROVIDER_DIALOG_WIDTH,
            components::ModalContent {
                header,
                subtitle,
                body,
                footer: self.ai_provider_editor.as_ref().map(|ed| {
                    self.ai_provider_footer(ed, cx)
                        .px(self.metrics().space(spacing::LOOSE))
                }),
            },
            components::ModalBehaviour {
                scroll: Some(scroll.clone()),
                ..Default::default()
            },
        ))
    }

    /// Reveal the chosen section even if the last settings visit was elsewhere.
    pub fn open_ai_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.open_ai_settings_item(super::settings::Item::AiProviders, cx);
    }

    fn open_ai_settings_item(&mut self, item: super::settings::Item, cx: &mut Context<Self>) {
        self.tool = None;
        self.settings_nav.select_item(item);
        self.settings_reveal_item(item.category(), item);
        self.workspace.select(Destination::Settings);
        self.stop_inactive_line_senders(cx);
        cx.notify();
    }

    /// Opens the new AI provider form in Settings (R2, R5).
    fn observe_ai_provider_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        editor.sync_inputs(cx);
        for field in [
            &editor.name,
            &editor.base_url,
            &editor.api_key,
            &editor.model,
            &editor.max_output_limit,
        ] {
            cx.observe(field, |view, _, cx| {
                if let Some(editor) = view.ai_provider_editor.as_mut()
                    && editor.sync_inputs(cx)
                {
                    cx.notify();
                }
            })
            .detach();
        }
    }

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
        let custom_model_input = cx.new(|cx| TextField::new(strings.add_model_placeholder, cx));
        let model_filter = cx.new(|cx| TextField::new(strings.model_dropdown_search, cx));
        let max_output_limit =
            cx.new(|cx| TextField::new(strings.field_max_output_placeholder, cx));
        let api_key = cx.new(|cx| {
            let mut field = TextField::new(strings.field_api_key_placeholder, cx);
            field.set_masked(true, cx);
            field.set_revealable(true, cx);
            field
        });
        cx.observe(&model_filter, |_, _, cx| cx.notify()).detach();
        self.ai_provider_delete = None;
        self.ai_provider_leave = None;
        self.ai_inline_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.chat_models
            .as_ref()
            .unwrap_or(&self.settings_scroll)
            .set_offset(Default::default());
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            revisions: None,
            http_focus: cx.focus_handle(),
            clear_focus: cx.focus_handle(),
            reuse_focus: cx.focus_handle(),
            reuse_key_from: None,
            fetch_focus: cx.focus_handle(),
            catalog_focus: cx.focus_handle(),
            advanced_focus: cx.focus_handle(),
            action_focus: std::array::from_fn(|_| cx.focus_handle()),
            id: None,
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            preset: AiProviderPreset::OpenAi,
            name,
            protocol: AiProtocol::OpenAiCompatible,
            base_url,
            model,
            models: Vec::new(),
            custom_model_input,
            model_filter,
            model_dropdown_open: false,
            catalog: Default::default(),
            max_output_limit,
            reasoning_effort: None,
            api_key,
            clear_api_key: false,
            allow_insecure_http: false,
            original: AiProviderOriginal {
                name: String::new(),
                protocol: AiProtocol::OpenAiCompatible,
                base_url: OPENAI_DEFAULT_BASE_URL.to_owned(),
                model: String::new(),
                models: Vec::new(),
                max_output_limit: String::new(),
                reasoning_effort: None,
                clear_api_key: false,
                allow_insecure_http: false,
            },
            name_problem: None,
            base_url_problem: None,
            model_problem: None,
            advanced: false,
            max_output_problem: None,
            problem: None,
            test_state: None,
            models_state: None,
        });
        self.observe_ai_provider_inputs(cx);
        cx.notify();
    }

    /// Opens the edit form for an existing AI provider in Settings (R2, R5).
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
        let custom_model_input = cx.new(|cx| TextField::new(strings.add_model_placeholder, cx));
        let model_filter = cx.new(|cx| TextField::new(strings.model_dropdown_search, cx));
        let max_out_text = provider
            .max_output_limit()
            .map(|n| n.to_string())
            .unwrap_or_default();
        let max_output_limit = cx.new(|cx| {
            TextField::with_text(
                strings.field_max_output_placeholder,
                max_out_text.clone(),
                cx,
            )
        });
        let api_key = cx.new(|cx| {
            let mut field = TextField::new(strings.field_api_key_placeholder, cx);
            field.set_masked(true, cx);
            field.set_revealable(true, cx);
            field
        });
        cx.observe(&model_filter, |_, _, cx| cx.notify()).detach();
        let existing_models = provider.models().to_vec();
        self.ai_provider_delete = None;
        self.ai_provider_leave = None;
        self.ai_inline_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.chat_models
            .as_ref()
            .unwrap_or(&self.settings_scroll)
            .set_offset(Default::default());
        self.next_ai_provider_generation = self.next_ai_provider_generation.wrapping_add(1);
        self.ai_provider_editor = Some(AiProviderEditor {
            revisions: None,
            http_focus: cx.focus_handle(),
            clear_focus: cx.focus_handle(),
            reuse_focus: cx.focus_handle(),
            reuse_key_from: None,
            fetch_focus: cx.focus_handle(),
            catalog_focus: cx.focus_handle(),
            advanced_focus: cx.focus_handle(),
            action_focus: std::array::from_fn(|_| cx.focus_handle()),
            id: Some(id),
            generation: self.next_ai_provider_generation.wrapping_sub(1),
            preset,
            name,
            protocol: provider.protocol(),
            base_url,
            model,
            models: existing_models.clone(),
            custom_model_input,
            model_filter,
            model_dropdown_open: false,
            catalog: Default::default(),
            max_output_limit,
            reasoning_effort: provider.reasoning_effort(),
            api_key,
            clear_api_key: false,
            allow_insecure_http: provider.allow_insecure_http(),
            original: AiProviderOriginal {
                name: provider.name().to_owned(),
                protocol: provider.protocol(),
                base_url: provider.base_url().to_owned(),
                model: provider.model().to_owned(),
                models: existing_models,
                max_output_limit: max_out_text,
                reasoning_effort: provider.reasoning_effort(),
                clear_api_key: false,
                allow_insecure_http: provider.allow_insecure_http(),
            },
            name_problem: None,
            base_url_problem: None,
            model_problem: None,
            advanced: false,
            max_output_problem: None,
            problem: None,
            test_state: None,
            models_state: None,
        });
        self.observe_ai_provider_inputs(cx);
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
        editor.cancel_requests();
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
        editor.cancel_requests();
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
        editor.sync_inputs(cx);
        editor.catalog.reset();
        editor.model_dropdown_open = false;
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

        if !self.ai_allow_provider_key_use(cx) {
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
        editor.sync_inputs(cx);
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
                let opened = !models.is_empty();
                editor.catalog.reset();
                editor.models_state = Some(AiModelsFetchState::Loaded { models });
                editor.catalog.reveal_on_fetch = opened && self.ai_provider_leave.is_none();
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
            editor.sync_inputs(cx);
            editor.cancel_connection_test();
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

        if !self.ai_allow_provider_key_use(cx) {
            return;
        }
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
            editor.cancel_connection_test();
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
        editor.sync_inputs(cx);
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
            self.ai_inline_focus_pending = Some(field.read(cx).focus_handle().clone());
            self.ai_provider_reveal_field.set(true);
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
            if !editor.accept_model_input(cx) {
                self.ai_inline_focus_pending =
                    Some(editor.custom_model_input.read(cx).focus_handle().clone());
                self.ai_provider_reveal_field.set(true);
                cx.notify();
                return;
            }
            editor.sync_inputs(cx);
            editor.name_problem = None;
            editor.base_url_problem = None;
            editor.model_problem = None;
            editor.max_output_problem = None;
            editor.problem = None;
            for field in [
                &editor.name,
                &editor.base_url,
                &editor.model,
                &editor.max_output_limit,
            ] {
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
        let models = editor.models.clone();
        let raw_max_out = editor.max_output_limit.read(cx).text().to_owned();
        let reasoning_effort = editor.reasoning_effort;
        let raw_key = editor.api_key.read(cx).text().trim().to_owned();
        let clear_key = editor.clear_api_key;
        let allow_insecure_http = if ai_requires_insecure_http_confirmation(&base_url).is_some() {
            editor.allow_insecure_http
        } else {
            false
        };
        let locale = self.workspace.locale();

        let parsed_max_output = match parse_optional_output_limit(&raw_max_out) {
            Ok(val) => val,
            Err(problem) => {
                let msg = copy::ai_book_problem_text(&problem, locale);
                if let Some(ed) = self.ai_provider_editor.as_mut() {
                    ed.max_output_problem = Some(msg);
                    let f = ed.max_output_limit.clone();
                    f.update(cx, |field, cx| field.set_invalid(true, cx));
                    self.ai_inline_focus_pending = Some(f.read(cx).focus_handle().clone());
                    self.ai_provider_reveal_field.set(true);
                }
                cx.notify();
                return;
            }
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
        if !self.ai_allow_provider_key_use(cx) {
            return;
        }
        if let Err(problem) = next.set_provider_models(saved_id, models) {
            self.report_ai_provider_form_error(copy::ai_book_problem_text(&problem, locale), cx);
            return;
        }
        if let Err(problem) =
            next.set_provider_options(saved_id, None, parsed_max_output, reasoning_effort)
        {
            self.report_ai_provider_form_error(copy::ai_book_problem_text(&problem, locale), cx);
            return;
        }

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
                    self.return_from_chat_models(cx);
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

    /// Renders the `Settings -> Workspace -> AI providers` page (R5, R9, R13).
    pub(super) fn settings_ai_providers_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let zh = locale == copy::Locale::Chinese;
        let strings = copy::ai_for(locale);
        let manage = self.ai_panel.manage_providers && self.chat_models.is_none();
        let editing = self.ai_provider_editor.is_some();

        let mut page = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG));

        // The page's own actions stand at the right of its head: the one way to add a
        // provider, and the switch that shows the destructive ones.
        let actions = (!editing).then(|| {
            let mut row = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT));
            row = row.child(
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
                .when_some(
                    self.settings_target_focus("settings.ai.add"),
                    |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if this.ai_providers.can_write() {
                        this.open_new_ai_provider(cx);
                    }
                })),
            );
            if self.chat_models.is_none()
                && (!self.ai_providers.providers().is_empty() || !self.ai_history.is_empty())
            {
                let label = match (zh, manage) {
                    (true, false) => "管理…",
                    (true, true) => "完成",
                    (false, false) => "Manage…",
                    (false, true) => "Done",
                };
                row = row.child(
                    components::compact_button(label, Variant::Ghost, metrics)
                        .id("settings.ai.manage")
                        .debug_selector(|| "settings.ai.manage".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ai_panel.manage_providers = !this.ai_panel.manage_providers;
                            this.ai_panel.pending_clear_all = false;
                            this.ai_provider_delete = None;
                            cx.notify();
                        })),
                );
            }
            if manage && !self.ai_history.is_empty() {
                row = row.child(
                    components::compact_button(strings.clear_all_history, Variant::Ghost, metrics)
                        .id("settings.ai.clear_history")
                        .debug_selector(|| "settings.ai.clear_history".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.ai_panel.pending_clear_all = true;
                            cx.notify();
                        })),
                );
            }
            row
        });
        if !editing {
            if self.chat_models.is_some() {
                page = page.child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(if zh {
                                    "编辑连接或选择默认提供商。"
                                } else {
                                    "Edit a connection or choose the default provider."
                                }),
                        )
                        .children(actions),
                );
            } else {
                page = page.child(self.ai_page_header(super::settings::Item::AiProviders, actions));
            }
        }
        if self.chat_models.is_none() && !editing {
            page = page.children(self.history_storage_banner(true, cx));
        }

        if !editing && self.ai_panel.pending_clear_all && !self.ai_history.is_empty() {
            page = page.child(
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

        if let Some(problem) = self.ai_providers.read_problem() {
            page = page.child(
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
            page = page.child(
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

        // The editor takes the page's place under the head, so the list it edits is
        // never half shown behind it.
        if let Some(editor) = self.ai_provider_editor.as_ref() {
            return page.child(self.render_ai_provider_editor(editor, cx));
        }

        if self.ai_providers.providers().is_empty() {
            return page.child(
                self.settings_surface_card("ai-providers").child(
                    div()
                        .debug_selector(|| "settings.ai.empty".to_owned())
                        .child(components::empty_state(
                            Icon::Plug,
                            strings.no_providers,
                            Some(SharedString::from(strings.settings_providers_hint)),
                            None,
                            metrics,
                        )),
                ),
            );
        }

        // One card per provider: what it is, where it talks to, and what it answers
        // with. The default one is the only card with the accent edge.
        let default_id = self.ai_providers.default_provider_id();
        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
        for (idx, provider) in self.ai_providers.providers().iter().enumerate() {
            let id = provider.id();
            let is_default = default_id == Some(id);
            let protocol_label = match provider.protocol() {
                AiProtocol::OpenAiCompatible => strings.protocol_openai,
                AiProtocol::OpenAiResponses => strings.protocol_openai_responses,
                AiProtocol::Anthropic => strings.protocol_anthropic,
            };

            let mut btn_row = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));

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
                components::compact_button(strings.edit_provider, Variant::Secondary, metrics)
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
            } else if manage {
                btn_row = btn_row.child(
                    components::compact_button(strings.delete_provider, Variant::Danger, metrics)
                        .id(("settings.ai.delete", idx))
                        .debug_selector(move || format!("settings.ai.delete.{idx}"))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.ai_provider_delete = Some(id);
                            cx.notify();
                        })),
                );
            }

            let model_count = provider.models().len()
                + usize::from(!provider.models().iter().any(|m| m == provider.model()));
            let models_label = if zh {
                format!("{model_count} 个模型")
            } else {
                if model_count == 1 {
                    "1 model".to_owned()
                } else {
                    format!("{model_count} models")
                }
            };
            let base_url = SharedString::from(provider.base_url().to_owned());

            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .p(metrics.scale(spacing::BASE))
                    .rounded(px(radius::LARGE))
                    .bg(theme::swatch(palette::CARD))
                    .border_1()
                    .border_color(theme::swatch(if is_default {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .debug_selector(move || format!("settings.ai.provider.{idx}"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(metrics.scale(spacing::TIGHT))
                            .w_full()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(metrics.scale(spacing::TIGHT))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .justify_center()
                                            .size(metrics.large_control_height())
                                            .rounded(px(radius::MEDIUM))
                                            .bg(theme::swatch(if is_default {
                                                palette::ACCENT_TINT
                                            } else {
                                                palette::SURFACE_SELECTED
                                            }))
                                            .child(icons::icon(
                                                Icon::Plug,
                                                metrics.icon_size(),
                                                theme::swatch(if is_default {
                                                    palette::ACCENT_ON_TINT
                                                } else {
                                                    palette::TEXT_SECONDARY
                                                }),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(metrics.body_size())
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(SharedString::from(
                                                self.ai_provider_label(provider),
                                            )),
                                    )
                                    .when(is_default, |row| {
                                        row.child(components::settings_pill_badge(
                                            strings.default_badge,
                                            Tone::Accent,
                                            metrics,
                                        ))
                                    })
                                    .when(provider.uses_insecure_remote_http(), |row| {
                                        row.child(components::settings_pill_badge(
                                            strings.insecure_http_badge,
                                            Tone::Warning,
                                            metrics,
                                        ))
                                    }),
                            )
                            .child(btn_row),
                    )
                    .child(
                        div()
                            .id(("settings.ai.provider.url", idx))
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .tooltip(components::tooltip(base_url.clone()))
                            .child(base_url),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w_0()
                                    .max_w_full()
                                    .gap(metrics.scale(spacing::HAIRLINE))
                                    .px(metrics.scale(spacing::NARROW))
                                    .py(px(components::HAIRLINE_WIDTH))
                                    .rounded(px(radius::SMALL))
                                    .bg(theme::swatch(palette::SURFACE_SELECTED))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_MUTED))
                                            .child(if zh {
                                                "默认模型"
                                            } else {
                                                "Default model"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(crate::app::terminal::monospace_family())
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(SharedString::from(provider.model().to_owned())),
                                    ),
                            )
                            .child(components::settings_pill_badge(
                                models_label,
                                Tone::Neutral,
                                metrics,
                            ))
                            .child(components::settings_pill_badge(
                                protocol_label,
                                Tone::Neutral,
                                metrics,
                            ))
                            .child(components::settings_pill_badge(
                                if provider.has_api_key() {
                                    strings.key_stored_badge
                                } else {
                                    strings.key_none_badge
                                },
                                if provider.has_api_key() {
                                    Tone::Positive
                                } else {
                                    Tone::Warning
                                },
                                metrics,
                            )),
                    ),
            );
        }
        page.child(list)
    }

    // Global, add host and add shortcut retain the first three handles;
    // edit buttons follow in list order. Search enters at the global rule.
    pub(super) fn ai_rule_entry_focus(
        &self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::FocusHandle {
        let mut entries = self.ai_rule_entries.borrow_mut();
        while entries.len() <= index {
            entries.push(cx.focus_handle());
        }
        entries[index].clone()
    }

    fn ai_rule_entry(&self, button: Div, index: usize, cx: &mut Context<Self>) -> Div {
        let focus = self.ai_rule_entry_focus(index, cx);
        let reveal = self.ai_rule_reveal.clone();
        let scroll = self.settings_scroll.clone();
        let inset = self.metrics().scale(spacing::TIGHT);
        button
            .track_focus(&focus)
            .focus(super::files_focus_ring)
            .on_children_prepainted(move |bounds, window, _| {
                if focus.is_focused(window)
                    && reveal.replace(false)
                    && let Some(label) = bounds.first()
                {
                    reveal_settings_row(&scroll, label.dilate(inset));
                    window.request_animation_frame();
                }
            })
    }

    fn return_to_rule_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        // Orphaned rules survive host deletion. With an empty address book
        // there is no Add Host Rule button, so return to the first rule.
        let index =
            if index == 1 && self.book.hosts().is_empty() && self.book.connections().is_empty() {
                if self.ai_providers.book().host_system_prompts().is_empty() {
                    2
                } else {
                    3
                }
            } else {
                index
            };
        self.ai_inline_focus_pending = Some(self.ai_rule_entry_focus(index, cx));
        self.ai_rule_reveal.set(true);
        self.settings_pending_reveal.set(false);
        self.settings_pending_reveal_item.set(None);
        cx.notify();
    }

    // The first children are the label/host selector (when present), then the
    // editable fields. Save and Cancel share the final row, after any error.
    fn ai_rule_form(
        &self,
        mut fields: Vec<gpui::FocusHandle>,
        actions: &[gpui::FocusHandle; 2],
        cx: &mut Context<Self>,
    ) -> Div {
        let first = usize::from(fields.len() == 1);
        let inputs = fields.len();
        fields.extend_from_slice(actions);
        let bounds = Rc::new(std::cell::RefCell::new(Vec::new()));
        let measured = bounds.clone();
        div()
            .on_children_prepainted({
                let reveal = self.ai_rule_reveal.clone();
                let focus = fields[0].clone();
                let scroll = self.settings_scroll.clone();
                move |rows, window, _| {
                    if focus.is_focused(window)
                        && reveal.replace(false)
                        && let Some(row) = rows.get(first)
                    {
                        reveal_settings_row(&scroll, *row);
                        window.request_animation_frame();
                    }
                    *measured.borrow_mut() = rows;
                }
            })
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if this.open_picker_kind().is_some() {
                    return;
                }
                if key.key == "down"
                    && key.modifiers.alt
                    && key.modifiers.number_of_modifiers() == 1
                    && fields[inputs] == this.ai_host_rule_actions[0]
                {
                    let count = this.book.hosts().len() + this.book.connections().len();
                    this.toggle_picker(PickerKind::AiHostRule, count, window, cx);
                    cx.stop_propagation();
                    return;
                }
                if key.key != "tab"
                    || key.modifiers.alt
                    || key.modifiers.control
                    || key.modifiers.platform
                {
                    return;
                }
                let Some(index) = fields.iter().position(|f| f.is_focused(window)) else {
                    return;
                };
                let delta = if key.modifiers.shift {
                    fields.len() - 1
                } else {
                    1
                };
                let next = (index + delta) % fields.len();
                this.settings_pending_reveal.set(false);
                this.settings_pending_reveal_item.set(None);
                window.focus(&fields[next]);
                let rows = bounds.borrow();
                if let Some(row) = if next < inputs {
                    rows.get(first + next)
                } else {
                    rows.last()
                } {
                    reveal_settings_row(&this.settings_scroll, *row);
                }
                cx.stop_propagation();
                cx.notify();
            }))
    }

    pub(super) fn settings_ai_rules_page(&self, cx: &mut Context<Self>) -> Div {
        let host_rules = self.ai_providers.book().host_system_prompts().len();
        let shortcuts = self.ai_providers.book().slash_templates().len();
        let mut entries = vec![];
        if let Some(global) = self.ai_panel.settings_global_rule.as_ref() {
            entries.push(global.read(cx).focus_handle().clone());
        } else {
            entries.push(self.ai_rule_entry_focus(0, cx));
        }
        if !self.book.hosts().is_empty() || !self.book.connections().is_empty() {
            entries.push(self.ai_rule_entry_focus(1, cx));
        }
        entries.extend((0..host_rules).map(|i| self.ai_rule_entry_focus(3 + i, cx)));
        entries.push(self.ai_rule_entry_focus(2, cx));
        entries.extend((0..shortcuts).map(|i| self.ai_rule_entry_focus(3 + host_rules + i, cx)));
        self.settings_surface_card("ai-rules")
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if this.open_picker_kind().is_some()
                    || key.key != "tab"
                    || key.modifiers.control
                    || key.modifiers.alt
                    || key.modifiers.platform
                {
                    return;
                }
                let next =
                    if this.ai_global_rule_actions[1].is_focused(window) && !key.modifiers.shift {
                        1
                    } else if let Some(index) = entries.iter().position(|f| f.is_focused(window)) {
                        if index == 0 && this.ai_panel.settings_global_rule.is_some() {
                            return;
                        }
                        (index
                            + if key.modifiers.shift {
                                entries.len() - 1
                            } else {
                                1
                            })
                            % entries.len()
                    } else {
                        return;
                    };
                this.settings_pending_reveal.set(false);
                this.settings_pending_reveal_item.set(None);
                this.ai_rule_reveal.set(true);
                window.focus(&entries[next]);
                cx.stop_propagation();
                cx.notify();
            }))
            .p(px(0.0))
            .gap(px(0.0))
            .child(self.settings_ai_rules_section(cx))
            .child(self.settings_ai_slash_section(cx))
    }

    /// Settings sub-section for Global and Per-host operational system rules (R2, R13).
    fn settings_ai_rules_section(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let can_write = self.ai_providers.can_write();
        let book = self.ai_providers.book();

        let mut section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "settings.ai.rules".to_owned())
            .child(self.settings_section_header(
                strings.rules_section_title,
                Some(strings.rules_section_hint),
            ));

        // Global system rule editor or read summary.
        if let Some(area) = self.ai_panel.settings_global_rule.as_ref() {
            section = section.child(
                self.ai_rule_form(
                    vec![area.read(cx).focus_handle().clone()],
                    &self.ai_global_rule_actions,
                    cx,
                )
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .p(metrics.scale(spacing::BASE))
                .rounded(px(radius::MEDIUM))
                .border_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .bg(theme::swatch(palette::SURFACE))
                .debug_selector(|| "settings.ai.global_rule.editor".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(strings.global_rule_label),
                )
                .child(area.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            components::compact_button(strings.save, Variant::Primary, metrics)
                                .id("settings.ai.global_rule.save")
                                .track_focus(&self.ai_global_rule_actions[0])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.global_rule.save".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_save_global_rule(cx);
                                    if this.ai_panel.settings_global_rule.is_none() {
                                        this.return_to_rule_entry(0, cx);
                                    }
                                })),
                        )
                        .child(
                            components::compact_button(strings.cancel, Variant::Ghost, metrics)
                                .id("settings.ai.global_rule.cancel")
                                .track_focus(&self.ai_global_rule_actions[1])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.global_rule.cancel".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_panel.settings_global_rule = None;
                                    if this.ai_panel.settings_global_rule.is_none() {
                                        this.return_to_rule_entry(0, cx);
                                    }
                                })),
                        ),
                ),
            );
        } else {
            let current_global = book.global_system_prompt().unwrap_or("");
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .p(metrics.scale(spacing::SNUG))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::SURFACE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .text_size(metrics.label_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(strings.global_rule_label),
                            )
                            .child(
                                self.ai_rule_entry(
                                    components::compact_button_with_state(
                                        strings.edit_provider,
                                        Variant::Ghost,
                                        if can_write {
                                            ControlState::Resting
                                        } else {
                                            ControlState::Disabled
                                        },
                                        metrics,
                                    ),
                                    0,
                                    cx,
                                )
                                .id("settings.ai.global_rule.edit")
                                .debug_selector(|| "settings.ai.global_rule.edit".to_owned())
                                .when(can_write, |btn| {
                                    btn.on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.ai_open_global_rule_editor(cx);
                                    }))
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(if current_global.is_empty() {
                                theme::swatch(palette::TEXT_MUTED)
                            } else {
                                theme::swatch(palette::TEXT_SECONDARY)
                            })
                            .whitespace_normal()
                            .child(SharedString::from(if current_global.is_empty() {
                                strings.global_rule_placeholder.to_owned()
                            } else {
                                current_global.to_owned()
                            })),
                    ),
            );
        }

        // Per-host rules list + add/edit form.
        let saved_hosts: Vec<(HostId, String)> = self
            .book
            .records()
            .iter()
            .map(|record| {
                (
                    record.id(),
                    format!("{} · {}", record.name(), self.record_target(record)),
                )
            })
            .collect();
        let has_hosts = !saved_hosts.is_empty();
        let mut host_header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.host_rules_label),
            );
        if has_hosts {
            let first_host_id = saved_hosts[0].0;
            host_header = host_header.child(
                self.ai_rule_entry(
                    components::compact_button_with_state(
                        strings.host_rule_add,
                        Variant::Secondary,
                        if can_write {
                            ControlState::Resting
                        } else {
                            ControlState::Disabled
                        },
                        metrics,
                    ),
                    1,
                    cx,
                )
                .id("settings.ai.host_rule.add")
                .debug_selector(|| "settings.ai.host_rule.add".to_owned())
                .when(can_write, |btn| {
                    btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.ai_open_host_rule_editor(first_host_id, cx);
                    }))
                }),
            );
        }
        section = section.child(host_header);

        if let Some(editing_host_id) = self.ai_panel.settings_host_rule_host
            && let Some(area) = self.ai_panel.settings_host_rule_prompt.as_ref()
        {
            let host_label = saved_hosts
                .iter()
                .find(|(id, _)| *id == editing_host_id)
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| editing_host_id.to_string());
            let host_ids: Vec<HostId> = saved_hosts.iter().map(|(id, _)| *id).collect();
            let host_items: Vec<PickerItem> = saved_hosts
                .iter()
                .enumerate()
                .map(|(i, (id, name))| {
                    PickerItem::new(format!("settings.ai.host_rule.host.{i}"), name.clone())
                        .tooltip(name.clone())
                        .chosen(*id == editing_host_id)
                })
                .collect();
            section = section.child(
                self.ai_rule_form(
                    vec![area.read(cx).focus_handle().clone()],
                    &self.ai_host_rule_actions,
                    cx,
                )
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .p(metrics.scale(spacing::BASE))
                .rounded(px(radius::MEDIUM))
                .border_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .bg(theme::swatch(palette::SURFACE))
                .debug_selector(|| "settings.ai.host_rule.editor".to_owned())
                .child(self.select_control_styled(
                    PickerKind::AiHostRule,
                    "settings.ai.host_rule.picker",
                    host_label.clone(),
                    None,
                    true,
                    components::TriggerShape::default(),
                    Some(SharedString::from(host_label)),
                    host_items,
                    move |this, index, _window, cx| {
                        if let Some(hid) = host_ids.get(index) {
                            this.ai_open_host_rule_editor(*hid, cx);
                        }
                    },
                    cx,
                ))
                .child(area.clone())
                .children(ai_inline_problem(
                    "settings.ai.host_rule.problem",
                    self.ai_panel.settings_host_rule_problem.as_deref(),
                    metrics,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            components::compact_button(strings.save, Variant::Primary, metrics)
                                .id("settings.ai.host_rule.save")
                                .track_focus(&self.ai_host_rule_actions[0])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.host_rule.save".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_save_host_rule(cx);
                                    if this.ai_panel.settings_host_rule_host.is_none() {
                                        this.return_to_rule_entry(1, cx);
                                    }
                                })),
                        )
                        .child(
                            components::compact_button(strings.cancel, Variant::Ghost, metrics)
                                .id("settings.ai.host_rule.cancel")
                                .track_focus(&self.ai_host_rule_actions[1])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.host_rule.cancel".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_panel.settings_host_rule_host = None;
                                    this.ai_panel.settings_host_rule_prompt = None;
                                    this.ai_panel.settings_host_rule_problem = None;
                                    if this.ai_panel.settings_host_rule_host.is_none() {
                                        this.return_to_rule_entry(1, cx);
                                    }
                                })),
                        ),
                ),
            );
        }

        if book.host_system_prompts().is_empty() {
            section = section.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(if has_hosts {
                        strings.host_rule_empty
                    } else {
                        strings.host_rule_no_hosts
                    }),
            );
        } else {
            let mut rules_list = div().flex().flex_col().w_full().min_w_0();
            for (ridx, rule) in book.host_system_prompts().iter().enumerate() {
                let hid = rule.host_id;
                let host_name = saved_hosts
                    .iter()
                    .find(|(id, _)| *id == hid)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| hid.to_string());
                rules_list = rules_list.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::TIGHT))
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .debug_selector(move || format!("settings.ai.host_rule.{ridx}"))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    div()
                                        .text_size(metrics.label_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .id(("settings.ai.host_rule.target", ridx))
                                        .debug_selector(move || {
                                            format!("settings.ai.host_rule.target.{ridx}")
                                        })
                                        .min_w_0()
                                        .truncate()
                                        .tooltip(components::tooltip(SharedString::from(
                                            host_name.clone(),
                                        )))
                                        .child(SharedString::from(host_name)),
                                )
                                .child(
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .whitespace_normal()
                                        .child(SharedString::from(rule.prompt.clone())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    self.ai_rule_entry(
                                        components::compact_button_with_state(
                                            strings.edit_provider,
                                            Variant::Ghost,
                                            if can_write {
                                                ControlState::Resting
                                            } else {
                                                ControlState::Disabled
                                            },
                                            metrics,
                                        ),
                                        3 + ridx,
                                        cx,
                                    )
                                    .id(("settings.ai.host_rule.edit", ridx))
                                    .debug_selector(move || {
                                        format!("settings.ai.host_rule.edit.{ridx}")
                                    })
                                    .when(can_write, |btn| {
                                        btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                                            this.ai_open_host_rule_editor(hid, cx);
                                        }))
                                    }),
                                )
                                .child(
                                    components::compact_button_with_state(
                                        strings.delete_provider,
                                        Variant::Danger,
                                        if can_write {
                                            ControlState::Resting
                                        } else {
                                            ControlState::Disabled
                                        },
                                        metrics,
                                    )
                                    .id(("settings.ai.host_rule.delete", ridx))
                                    .when(can_write, |btn| {
                                        btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                                            this.ai_delete_host_rule(hid, cx);
                                        }))
                                    }),
                                ),
                        ),
                );
            }
            section = section.child(rules_list);
        }

        section
    }

    /// Settings sub-section for user-defined custom `/` slash command templates (R2, R13).
    fn settings_ai_slash_section(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let can_write = self.ai_providers.can_write();
        let templates = self.ai_providers.book().slash_templates();

        let mut section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "settings.ai.slash".to_owned())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(div().flex_1().min_w_0().child(self.settings_section_header(
                        strings.slash_section_title,
                        Some(strings.slash_section_hint),
                    )))
                    .child(
                        self.ai_rule_entry(
                            components::compact_button_with_state(
                                strings.slash_add,
                                Variant::Secondary,
                                if can_write {
                                    ControlState::Resting
                                } else {
                                    ControlState::Disabled
                                },
                                metrics,
                            )
                            .flex_none(),
                            2,
                            cx,
                        )
                        .id("settings.ai.slash.add")
                        .debug_selector(|| "settings.ai.slash.add".to_owned())
                        .when(can_write, |btn| {
                            btn.on_click(cx.listener(|this, _ev, _w, cx| {
                                this.ai_open_slash_template_editor(None, cx);
                            }))
                        }),
                    ),
            );

        if self.ai_panel.settings_slash_editing.is_some()
            && let (Some(cmd_f), Some(title_f), Some(prompt_f)) = (
                self.ai_panel.settings_slash_cmd.as_ref(),
                self.ai_panel.settings_slash_title.as_ref(),
                self.ai_panel.settings_slash_prompt.as_ref(),
            )
        {
            section = section.child(
                self.ai_rule_form(
                    vec![
                        cmd_f.read(cx).focus_handle().clone(),
                        title_f.read(cx).focus_handle().clone(),
                        prompt_f.read(cx).focus_handle().clone(),
                    ],
                    &self.ai_slash_actions,
                    cx,
                )
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .p(metrics.scale(spacing::BASE))
                .rounded(px(radius::MEDIUM))
                .border_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .bg(theme::swatch(palette::SURFACE))
                .debug_selector(|| "settings.ai.slash.editor".to_owned())
                .child(components::field_row(strings.slash_cmd_label, metrics).child(cmd_f.clone()))
                .child(
                    components::field_row(strings.slash_title_label, metrics)
                        .child(title_f.clone()),
                )
                .child(
                    components::field_row(strings.slash_prompt_label, metrics)
                        .child(prompt_f.clone()),
                )
                .children(ai_inline_problem(
                    "settings.ai.slash.problem",
                    self.ai_panel.settings_slash_problem.as_deref(),
                    metrics,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            components::compact_button(strings.save, Variant::Primary, metrics)
                                .id("settings.ai.slash.save")
                                .track_focus(&self.ai_slash_actions[0])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.slash.save".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_save_slash_template(cx);
                                    if this.ai_panel.settings_slash_editing.is_none() {
                                        this.return_to_rule_entry(2, cx);
                                    }
                                })),
                        )
                        .child(
                            components::compact_button(strings.cancel, Variant::Ghost, metrics)
                                .id("settings.ai.slash.cancel")
                                .track_focus(&self.ai_slash_actions[1])
                                .focus(super::files_focus_ring)
                                .debug_selector(|| "settings.ai.slash.cancel".to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_panel.settings_slash_editing = None;
                                    this.ai_panel.settings_slash_problem = None;
                                    if this.ai_panel.settings_slash_editing.is_none() {
                                        this.return_to_rule_entry(2, cx);
                                    }
                                })),
                        ),
                ),
            );
        }

        if templates.is_empty() {
            section = section.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.slash_empty),
            );
        } else {
            let mut slash_list = div().flex().flex_col().w_full().min_w_0();
            for (sidx, tpl) in templates.iter().enumerate() {
                let tpl_id = tpl.id.clone();
                let del_id = tpl.id.clone();
                slash_list = slash_list.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::TIGHT))
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .debug_selector(move || format!("settings.ai.slash.{sidx}"))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .child(
                                            components::settings_pill_badge(
                                                format!("/{}", tpl.command),
                                                Tone::Accent,
                                                metrics,
                                            )
                                            .font_family(crate::app::terminal::monospace_family()),
                                        )
                                        .child(
                                            div()
                                                .text_size(metrics.label_size())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(SharedString::from(tpl.title.clone())),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .whitespace_normal()
                                        .child(SharedString::from(tpl.prompt.clone())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    self.ai_rule_entry(
                                        components::compact_button_with_state(
                                            strings.edit_provider,
                                            Variant::Ghost,
                                            if can_write {
                                                ControlState::Resting
                                            } else {
                                                ControlState::Disabled
                                            },
                                            metrics,
                                        ),
                                        3 + self.ai_providers.book().host_system_prompts().len()
                                            + sidx,
                                        cx,
                                    )
                                    .id(("settings.ai.slash.edit", sidx))
                                    .debug_selector(move || {
                                        format!("settings.ai.slash.edit.{sidx}")
                                    })
                                    .when(can_write, |btn| {
                                        btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                                            this.ai_open_slash_template_editor(
                                                Some(tpl_id.clone()),
                                                cx,
                                            );
                                        }))
                                    }),
                                )
                                .child(
                                    components::compact_button_with_state(
                                        strings.delete_provider,
                                        Variant::Danger,
                                        if can_write {
                                            ControlState::Resting
                                        } else {
                                            ControlState::Disabled
                                        },
                                        metrics,
                                    )
                                    .id(("settings.ai.slash.delete", sidx))
                                    .when(can_write, |btn| {
                                        btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                                            this.ai_delete_slash_template(&del_id, cx);
                                        }))
                                    }),
                                ),
                        ),
                );
            }
            section = section.child(slash_list);
        }

        section
    }

    fn ai_open_global_rule_editor(&mut self, cx: &mut Context<Self>) {
        self.ai_rule_reveal.set(true);
        self.settings_pending_reveal.set(false);
        self.settings_pending_reveal_item.set(None);
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let initial = self
            .ai_providers
            .book()
            .global_system_prompt()
            .unwrap_or("")
            .to_owned();
        let area = cx.new(|cx| {
            let mut a = TextArea::new(initial, metrics.scale(AI_RULE_AREA_MAX_HEIGHT), cx);
            a.set_placeholder(strings.global_rule_placeholder, cx);
            a
        });
        self.ai_inline_focus_pending = Some(area.read(cx).focus_handle().clone());
        self.ai_panel.settings_global_rule = Some(area);
        cx.notify();
    }

    fn ai_save_global_rule(&mut self, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let text = self
            .ai_panel
            .settings_global_rule
            .as_ref()
            .map(|a| a.read(cx).text().to_owned())
            .unwrap_or_default();
        let value = (!text.trim().is_empty()).then_some(text);
        match self.ai_providers.set_global_system_prompt(value) {
            Ok(()) => {
                self.ai_panel.settings_global_rule = None;
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_rules_saved,
                    None,
                    cx,
                );
            }
            Err(err) => {
                self.toast(Tone::Danger, err.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    fn ai_finish_draft_hint(&self) -> String {
        if self.workspace.locale() == copy::Locale::Chinese {
            "请先保存或取消当前编辑，再切换。"
        } else {
            "Save or cancel the current draft before switching."
        }
        .to_owned()
    }

    fn ai_open_host_rule_editor(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        self.ai_rule_reveal.set(true);
        self.settings_pending_reveal.set(false);
        self.settings_pending_reveal_item.set(None);
        if let (Some(previous), Some(area)) = (
            self.ai_panel.settings_host_rule_host,
            self.ai_panel.settings_host_rule_prompt.as_ref(),
        ) && area.read(cx).text()
            != self
                .ai_providers
                .book()
                .host_system_prompt(previous)
                .unwrap_or_default()
        {
            self.ai_panel.settings_host_rule_problem =
                (host_id != previous).then(|| self.ai_finish_draft_hint());
            self.ai_inline_focus_pending = Some(area.read(cx).focus_handle().clone());
            cx.notify();
            return;
        }
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let initial = self
            .ai_providers
            .book()
            .host_system_prompt(host_id)
            .unwrap_or("")
            .to_owned();
        let area = cx.new(|cx| {
            let mut a = TextArea::new(initial, metrics.scale(AI_RULE_AREA_MAX_HEIGHT), cx);
            a.set_placeholder(strings.host_rule_placeholder, cx);
            a
        });
        self.ai_inline_focus_pending = Some(area.read(cx).focus_handle().clone());
        self.ai_panel.settings_host_rule_host = Some(host_id);
        self.ai_panel.settings_host_rule_prompt = Some(area);
        self.ai_panel.settings_host_rule_problem = None;
        cx.notify();
    }

    fn ai_save_host_rule(&mut self, cx: &mut Context<Self>) {
        let Some(host_id) = self.ai_panel.settings_host_rule_host else {
            return;
        };
        let locale = self.workspace.locale();
        let text = self
            .ai_panel
            .settings_host_rule_prompt
            .as_ref()
            .map(|a| a.read(cx).text().to_owned())
            .unwrap_or_default();
        match self.ai_providers.set_host_system_prompt(host_id, text) {
            Ok(()) => {
                self.ai_panel.settings_host_rule_host = None;
                self.ai_panel.settings_host_rule_prompt = None;
                self.ai_panel.settings_host_rule_problem = None;
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_rules_saved,
                    None,
                    cx,
                );
            }
            Err(err) => {
                self.ai_panel.settings_host_rule_problem = Some(err.text(locale));
            }
        }
        cx.notify();
    }

    fn ai_delete_host_rule(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.ai_providers.remove_host_system_prompt(host_id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_rules_saved,
                    None,
                    cx,
                );
            }
            Ok(false) => {}
            Err(err) => {
                self.toast(Tone::Danger, err.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    fn ai_open_slash_template_editor(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.ai_rule_reveal.set(true);
        self.settings_pending_reveal.set(false);
        self.settings_pending_reveal_item.set(None);
        if let Some(previous) = &self.ai_panel.settings_slash_editing {
            let old = previous
                .as_deref()
                .and_then(|key| self.ai_providers.book().get_slash_template(key));
            let panel = &self.ai_panel;
            if panel
                .settings_slash_cmd
                .as_ref()
                .is_some_and(|f| f.read(cx).text() != old.map_or("", |v| &v.command))
                || panel
                    .settings_slash_title
                    .as_ref()
                    .is_some_and(|f| f.read(cx).text() != old.map_or("", |v| &v.title))
                || panel
                    .settings_slash_prompt
                    .as_ref()
                    .is_some_and(|f| f.read(cx).text() != old.map_or("", |v| &v.prompt))
            {
                self.ai_panel.settings_slash_problem =
                    (*previous != id).then(|| self.ai_finish_draft_hint());
                self.ai_inline_focus_pending = self
                    .ai_panel
                    .settings_slash_cmd
                    .as_ref()
                    .map(|f| f.read(cx).focus_handle().clone());
                cx.notify();
                return;
            }
        }
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let existing = id
            .as_deref()
            .and_then(|tid| self.ai_providers.book().get_slash_template(tid))
            .cloned();
        let (init_cmd, init_title, init_prompt) = match existing {
            Some(tpl) => (tpl.command, tpl.title, tpl.prompt),
            None => (String::new(), String::new(), String::new()),
        };
        let cmd_f = cx.new(|cx| TextField::with_text(strings.slash_cmd_placeholder, init_cmd, cx));
        let title_f =
            cx.new(|cx| TextField::with_text(strings.slash_title_placeholder, init_title, cx));
        let prompt_f = cx.new(|cx| {
            let mut a = TextArea::new(init_prompt, metrics.scale(AI_RULE_AREA_MAX_HEIGHT), cx);
            a.set_placeholder(strings.slash_prompt_placeholder, cx);
            a
        });
        self.ai_inline_focus_pending = Some(cmd_f.read(cx).focus_handle().clone());
        self.ai_panel.settings_slash_editing = Some(id);
        self.ai_panel.settings_slash_cmd = Some(cmd_f);
        self.ai_panel.settings_slash_title = Some(title_f);
        self.ai_panel.settings_slash_prompt = Some(prompt_f);
        self.ai_panel.settings_slash_problem = None;
        cx.notify();
    }

    fn ai_save_slash_template(&mut self, cx: &mut Context<Self>) {
        let Some(editing_id) = self.ai_panel.settings_slash_editing.clone() else {
            return;
        };
        let locale = self.workspace.locale();
        let cmd = self
            .ai_panel
            .settings_slash_cmd
            .as_ref()
            .map(|f| f.read(cx).text().to_owned())
            .unwrap_or_default();
        let title = self
            .ai_panel
            .settings_slash_title
            .as_ref()
            .map(|f| f.read(cx).text().to_owned())
            .unwrap_or_default();
        let prompt = self
            .ai_panel
            .settings_slash_prompt
            .as_ref()
            .map(|a| a.read(cx).text().to_owned())
            .unwrap_or_default();
        let res = match editing_id {
            Some(id) => self
                .ai_providers
                .update_slash_template(&id, cmd, title, prompt),
            None => self
                .ai_providers
                .create_slash_template(cmd, title, prompt)
                .map(|_| ()),
        };
        match res {
            Ok(()) => {
                self.ai_panel.settings_slash_editing = None;
                self.ai_panel.settings_slash_problem = None;
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_slash_saved,
                    None,
                    cx,
                );
            }
            Err(err) => {
                self.ai_panel.settings_slash_problem = Some(err.text(locale));
            }
        }
        cx.notify();
    }

    fn ai_delete_slash_template(&mut self, id: &str, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.ai_providers.remove_slash_template(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::ai_for(locale).toast_slash_deleted,
                    None,
                    cx,
                );
            }
            Ok(false) => {}
            Err(err) => {
                self.toast(Tone::Danger, err.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// The date sections the conversation list draws now, under its search and
    /// filter: each section's key and its rows, for a test.
    #[cfg(test)]
    pub(crate) fn ai_sidebar_sections_for_test(
        &self,
        cx: &App,
    ) -> Vec<(&'static str, std::ops::Range<usize>)> {
        let query = self
            .ai_panel
            .sidebar_search
            .as_ref()
            .map(|field| field.read(cx).text().trim().to_ascii_lowercase())
            .unwrap_or_default();
        let updated: Vec<u64> = self
            .ai_sidebar_threads(&query, self.ai_panel.sidebar_scope)
            .iter()
            .map(|conv| conv.updated_unix)
            .collect();
        let today = copy::ai_ux::local_day_number(now_unix());
        ai_history_sections(&updated, today, copy::ai_ux::local_day_number)
            .into_iter()
            .map(|(group, rows)| (group.key(), rows))
            .collect()
    }

    /// The date sections of a newest-first list of update times read at `now` in a
    /// zone `offset_secs` east of UTC: each section's key and its rows, for a test.
    #[cfg(test)]
    pub(crate) fn ai_history_sections_for_test(
        updated_newest_first: &[u64],
        now: u64,
        offset_secs: i32,
    ) -> Vec<(&'static str, std::ops::Range<usize>)> {
        let today = copy::ai_ux::day_number_at(now, offset_secs);
        ai_history_sections(updated_newest_first, today, |unix| {
            copy::ai_ux::day_number_at(unix, offset_secs)
        })
        .into_iter()
        .map(|(group, rows)| (group.key(), rows))
        .collect()
    }

    /// Whether the actions under message `idx` show without the pointer, for tests.
    #[cfg(test)]
    pub(crate) fn ai_reply_actions_pinned_for_test(&self, idx: usize) -> bool {
        let latest_reply = self
            .ai_history
            .get(&self.ai_conversation_id())
            .and_then(|thread| latest_assistant_index(&thread.messages));
        self.ai_reply_actions_pinned(idx, self.ai_keyboard_reply(), latest_reply)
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
    pub(crate) fn ai_provider_editor_name_for_test(&self, cx: &App) -> Option<String> {
        self.ai_provider_editor
            .as_ref()
            .map(|editor| editor.name.read(cx).text().to_owned())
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

    /// The composer itself, for a test.
    #[cfg(test)]
    pub(crate) fn ai_prompt_area_for_test(&self) -> Option<gpui::Entity<TextArea>> {
        self.ai_panel.prompt.clone()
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
        self.ai_panel
            .history_question
            .as_ref()
            .is_some_and(|question| question.action == AiHistoryAction::Clear)
    }

    /// Number of explicitly attached AI context chips, for a test.
    #[cfg(test)]
    pub(crate) fn ai_context_len_for_test(&self) -> usize {
        self.ai_panel.context.chips().len()
    }

    #[cfg(test)]
    pub(crate) fn ai_review_target_for_test(&self, cx: &gpui::App) -> Option<String> {
        let pending = self
            .ai_panel
            .streams
            .get(&self.ai_conversation_id())?
            .current_approval
            .as_ref()?;
        Some(self.ai_review_target(pending, cx))
    }

    #[cfg(test)]
    pub(crate) fn ai_deny_focused_for_test(&self, window: &Window) -> bool {
        self.ai_panel
            .streams
            .get(&self.ai_conversation_id())
            .is_some_and(|stream| {
                stream
                    .current_approval
                    .as_ref()
                    .is_some_and(|p| p.deny_focus.is_focused(window))
                    || stream
                        .current_multi_file_approval
                        .as_ref()
                        .is_some_and(|b| b.deny_focus.is_focused(window))
            })
    }

    /// Name of the tool currently paused for inline human approval in `conv_id`, for a test.
    #[cfg(test)]
    pub(crate) fn ai_pending_approval_tool_for_test(&self, conv_id: &str) -> Option<String> {
        self.ai_panel
            .streams
            .get(conv_id)
            .and_then(|stream| stream.current_approval.as_ref())
            .map(|pending| pending.operation.tool_name().to_owned())
    }

    /// Sorted per-session non-high-risk tool allowlist for `conv_id`, for a test.
    #[cfg(test)]
    pub(crate) fn ai_session_allowed_tools_for_test(&self, conv_id: &str) -> Vec<String> {
        self.ai_panel.session_allowed_tools_list(conv_id)
    }

    /// Grants a per-session tool allowance in `conv_id`, for a test.
    #[cfg(test)]
    pub(crate) fn ai_allow_tool_in_session_for_test(&mut self, conv_id: &str, tool_name: &str) {
        self.ai_panel.allow_tool_in_session(conv_id, tool_name);
    }

    /// The panel's error and whether the last turn can be retried, for a test.
    #[cfg(test)]
    pub(crate) fn ai_retry_state_for_test(&self) -> (Option<String>, bool) {
        let conv_id = self.ai_conversation_id();
        let active_last = self
            .ai_panel
            .last_requests
            .get(&conv_id)
            .or_else(|| self.ai_panel.last_requests.values().find(|l| l.retryable))
            .or_else(|| self.ai_panel.last_requests.values().next());
        let retryable = active_last.is_some_and(|l| l.retryable);
        let failure = active_last
            .filter(|l| l.retryable)
            .and_then(|l| l.failure.clone());
        let start_err = self
            .ai_panel
            .start_error_for(&conv_id)
            .map(str::to_owned)
            .or_else(|| self.ai_panel.start_errors.values().next().cloned());
        (start_err.or(failure), retryable)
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
        let stop = self.ai_panel.is_streaming_conversation(&conversation);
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

    /// Whether a surface move still owes the transcript its exact placement, for a test.
    #[cfg(test)]
    pub(crate) fn ai_place_pending_for_test(&self) -> bool {
        self.ai_panel.place_anchor.is_some()
    }

    /// Whether the transcript on screen offers the way back to its end, and whether it
    /// says text arrived unseen, as the last frame drew it, for a test. The test window
    /// keeps the bounds of an element it no longer draws, so they cannot say this.
    #[cfg(test)]
    pub(crate) fn ai_way_down_for_test(&self) -> Option<bool> {
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        let conversation = self.ai_conversation_id();
        // The empty page offers no way down, as the transcript's draw decides (R11).
        let empty = self
            .ai_history
            .get(&conversation)
            .is_none_or(|conv| conv.messages.is_empty())
            && self.ai_panel.partial_for(&conversation).is_none();
        if empty {
            return None;
        }
        self.ai_panel.way_down(&conversation, slack)
    }

    /// Scrolls the transcript `distance` down from its top, the way its End and Page
    /// keys do, for a test.
    #[cfg(test)]
    pub(crate) fn ai_scroll_transcript_for_test(&mut self, distance: f32) {
        self.ai_panel
            .scroll
            .set_offset(gpui::point(px(0.0), px(-distance)));
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        self.ai_panel.sync_follow(slack);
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

    /// The tooltip of the composer's model drop-down for the current conversation, for
    /// a test.
    #[cfg(test)]
    pub(crate) fn ai_model_tooltip_for_test(&self) -> Option<String> {
        self.ai_resolve_model_for(&self.ai_conversation_id())
            .map(|resolved| self.ai_model_label(&resolved))
    }

    /// The composer's token count and its tooltip for the conversation on screen, for
    /// a test.
    #[cfg(test)]
    pub(crate) fn ai_usage_for_test(&self) -> Option<(String, String)> {
        self.ai_usage_indicator(&self.ai_conversation_id())
    }

    /// The mode switch's tooltip for the conversation on screen, for a test.
    #[cfg(test)]
    pub(crate) fn ai_mode_tooltip_for_test(&self) -> String {
        self.ai_mode_tooltip(self.ai_assistant_mode_for(&self.ai_conversation_id()))
    }

    /// Adds one message sent at `created_unix` to a conversation's local history, for
    /// a test.
    #[cfg(test)]
    pub(crate) fn ai_push_history_at_for_test(
        &mut self,
        conversation_id: &str,
        role: AiMessageRole,
        content: &str,
        created_unix: u64,
        cx: &mut Context<Self>,
    ) {
        self.ai_history.push_message(
            conversation_id.to_owned(),
            None,
            AiHistoryMessage::new(role, content, created_unix),
        );
        cx.notify();
    }

    /// The terminal a code block's Insert and Run name in their tooltips, for a test.
    #[cfg(test)]
    pub(crate) fn ai_code_target_for_test(&self, cx: &App) -> Option<String> {
        self.ai_code_target(cx).map(|name| name.to_string())
    }

    /// Adds one whole message to a conversation's local history, for a test.
    #[cfg(test)]
    pub(crate) fn ai_push_message_for_test(
        &mut self,
        conversation_id: &str,
        message: AiHistoryMessage,
        cx: &mut Context<Self>,
    ) {
        self.ai_history
            .push_message(conversation_id.to_owned(), None, message);
        cx.notify();
    }

    /// The kind of the kept failure of the conversation on screen, for a test.
    #[cfg(test)]
    pub(crate) fn ai_failure_kind_for_test(&self) -> Option<AiFailureKind> {
        self.ai_panel
            .last_requests
            .get(&self.ai_conversation_id())
            .and_then(|last| last.failure_kind)
    }

    /// The conversation a running reply belongs to and how much of it has arrived,
    /// for a test.
    #[cfg(test)]
    pub(crate) fn ai_stream_for_test(&self) -> Option<(String, usize)> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .streams
            .get(&conv_id)
            .or_else(|| self.ai_panel.streams.values().next())
            .map(|stream| (stream.conversation_id.clone(), stream.partial.len()))
    }

    /// The provider the panel sends to, for a test.
    #[cfg(test)]
    pub(crate) fn ai_active_provider_for_test(&self) -> Option<AiProviderId> {
        self.active_ai_provider().map(AiProviderConfig::id)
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

    /// Whether the docked panel's composer row is drawn compact, for a test.
    #[cfg(test)]
    pub(crate) fn ai_composer_compact_for_test(&self) -> bool {
        self.ai_composer_compact(AiSurfaceMode::SidePanel)
    }

    /// Whether the in-chat find bar is open, for a test.
    #[cfg(test)]
    pub(crate) fn ai_in_chat_find_open_for_test(&self) -> bool {
        self.ai_panel.in_chat_find_open
    }

    /// Whether the providers cannot be read, the history cannot be read, and the
    /// history could not be saved, for a test.
    #[cfg(test)]
    pub(crate) fn ai_storage_problems_for_test(&self) -> (bool, bool, bool) {
        (
            self.ai_providers.read_problem().is_some(),
            self.ai_history.read_problem().is_some(),
            self.ai_history.write_problem().is_some(),
        )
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
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .start_error_for(&conv_id)
            .map(str::to_owned)
            .or_else(|| self.ai_panel.start_errors.values().next().cloned())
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
    pub(crate) fn ai_global_rule_open_for_test(&self) -> bool {
        self.ai_panel.settings_global_rule.is_some()
    }

    #[cfg(test)]
    pub(crate) fn ai_mention_items_for_test(&self, cx: &App) -> Vec<(String, String)> {
        self.ai_mention_matches(cx)
            .into_iter()
            .map(|item| (item.selector, item.title))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn ai_mention_highlight_for_test(&self) -> usize {
        self.ai_panel.mention_highlight
    }

    #[cfg(test)]
    pub(crate) fn ai_mention_scroll_offset_y_for_test(&self) -> gpui::Pixels {
        self.ai_panel.mention_scroll.offset().y
    }

    #[cfg(test)]
    pub(crate) fn ai_mention_child_index_for_test(&self, target_idx: usize, cx: &App) -> usize {
        let items = self.ai_mention_matches(cx);
        ai_mention_child_index(&items, target_idx)
    }

    #[cfg(test)]
    pub(crate) fn ai_mention_item_screen_bounds_for_test(
        &self,
        target_idx: usize,
        cx: &App,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let child_idx = self.ai_mention_child_index_for_test(target_idx, cx);
        let mut bounds = self.ai_panel.mention_scroll.bounds_for_item(child_idx)?;
        bounds.origin += self.ai_panel.mention_scroll.offset();
        Some(bounds)
    }

    #[cfg(test)]
    pub(crate) fn ai_pending_sftp_diff_for_test(&self) -> Option<shellune_mcp::SftpWriteDiff> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .streams
            .get(&conv_id)
            .and_then(|s| s.current_approval.as_ref())
            .and_then(|p| p.sftp_write_diff.clone())
    }

    #[cfg(test)]
    pub(crate) fn ai_pending_approval_risk_high_for_test(&self) -> Option<bool> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .streams
            .get(&conv_id)
            .and_then(|s| s.current_approval.as_ref())
            .map(|p| p.risk.is_high())
    }

    #[cfg(test)]
    pub(crate) fn ai_pending_payload_editor_for_test(&self) -> Option<Entity<TextArea>> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .streams
            .get(&conv_id)
            .and_then(|s| s.current_approval.as_ref())
            .and_then(|p| p.payload_editor.clone())
    }

    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn ai_multi_file_batch_summary_for_test(
        &self,
    ) -> Option<(usize, Vec<(bool, bool, shellune_mcp::SftpWriteDiff)>)> {
        let conv_id = self.ai_conversation_id();
        let batch = self
            .ai_panel
            .streams
            .get(&conv_id)?
            .current_multi_file_approval
            .as_ref()?;
        let items = batch
            .items
            .iter()
            .map(|i| (i.approved, i.risk.is_high(), i.sftp_write_diff.clone()))
            .collect();
        Some((batch.selected_index, items))
    }

    #[cfg(test)]
    pub(crate) fn ai_multi_file_editor_for_test(&self) -> Option<Entity<TextArea>> {
        let conv_id = self.ai_conversation_id();
        self.ai_panel
            .streams
            .get(&conv_id)?
            .current_multi_file_approval
            .as_ref()?
            .selected()
            .map(|i| i.payload_editor.clone())
    }

    #[cfg(test)]
    pub(crate) fn ai_seed_multi_step_rejection_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let call1 = AiToolCall::new(
            "reject_plan_1",
            "read_monitor_metrics",
            serde_json::json!({ "session_id": session_id.to_string() }).to_string(),
        );
        let call2 = AiToolCall::new(
            "reject_plan_2",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/step2.conf",
                "content": "step2=1\n",
            })
            .to_string(),
        );
        let call3 = AiToolCall::new(
            "reject_plan_3",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/step3.conf",
                "content": "step3=1\n",
            })
            .to_string(),
        );
        stream.record_plan_calls(&[call1.clone(), call2.clone(), call3.clone()]);
        stream.set_plan_step_status(
            &call1.id,
            AiPlanStepStatus::Completed,
            Some("CPU 12%".to_owned()),
        );
        stream.tool_records.push(AiStoredToolRecord {
            tool_name: call1.name,
            target: Some(session_id.to_string()),
            status: "ok".to_owned(),
            input_summary: None,
            result_summary: Some("CPU 12%".to_owned()),
            redacted: false,
            duration_ms: Some(15),
        });
        stream.pending_calls.push_back(call3);
        self.ai_panel.streams.insert(conv_id.clone(), stream);

        let session_label = self.tab_trusted_title(session_id);
        let op2 = ApprovalOperation::SftpWriteFile {
            session_id: session_id.to_string(),
            session_label,
            remote_path: "/tmp/step2.conf".to_owned(),
            content: "step2=1\n".to_owned(),
        };
        let risk2 = assess_approval_risk_with_context(&op2, ApprovalContext::default());
        self.ai_present_write_approval(
            &conv_id,
            call2,
            op2,
            ApprovalContext::default(),
            risk2,
            None,
            Some(SftpWritePreview::modified(
                "step2=0\n".to_owned(),
                "step2=1\n",
            )),
            cx,
        );
    }

    #[cfg(test)]
    pub(crate) fn ai_run_interrupted_multi_file_queue_for_test(
        &mut self,
        session_id: SessionId,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let call0 = AiToolCall::new(
            "mf_q_0",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/f0.conf",
                "content": "a=1\n",
            })
            .to_string(),
        );
        let call1 = AiToolCall::new(
            "mf_q_1",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/f1.conf",
                "content": "b=1\n",
            })
            .to_string(),
        );
        let call2 = AiToolCall::new(
            "mf_q_2",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/f2.conf",
                "content": "c=1\n",
            })
            .to_string(),
        );
        stream.record_plan_calls(&[call0.clone(), call1.clone(), call2.clone()]);
        stream.set_plan_step_status(
            &call0.id,
            AiPlanStepStatus::Completed,
            Some("Wrote /tmp/f0.conf".to_owned()),
        );
        stream.tool_records.push(AiStoredToolRecord {
            tool_name: call0.name,
            target: Some("/tmp/f0.conf".to_owned()),
            status: "ok".to_owned(),
            input_summary: None,
            result_summary: Some("Wrote /tmp/f0.conf".to_owned()),
            redacted: false,
            duration_ms: Some(12),
        });
        // The first file completed before cancellation or a session replacement.
        stream.cancel_remaining_requested = cancelled;
        self.ai_panel.streams.insert(conv_id.clone(), stream);
        let session_label = self.tab_trusted_title(session_id);
        let session_tag = self
            .internal_tool_preflight_terminal(&session_id.to_string(), cx)
            .ok()
            .and_then(|info| info.session_tag)
            .map(|mut tag| {
                if !cancelled {
                    tag.generation = tag.generation.wrapping_add(1);
                }
                tag
            });
        let queue: VecDeque<_> = [
            ("/tmp/f1.conf", "b=1\n", call1),
            ("/tmp/f2.conf", "c=1\n", call2),
        ]
        .into_iter()
        .map(|(path, content, call)| {
            let op = ApprovalOperation::SftpWriteFile {
                session_id: session_id.to_string(),
                session_label: session_label.clone(),
                remote_path: path.to_owned(),
                content: content.to_owned(),
            };
            ApprovedFile {
                call,
                operation: op,
                input_summary: None,
                session_tag,
            }
        })
        .collect();
        self.ai_execute_multi_file_queue(conv_id, queue, cx);
    }

    #[cfg(test)]
    pub(crate) fn ai_start_and_cancel_multi_file_preflight_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> bool {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let call0 = AiToolCall::new(
            "pf_cancel_0",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/pf0.conf",
                "content": "x=1\n",
            })
            .to_string(),
        );
        let call1 = AiToolCall::new(
            "pf_cancel_1",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/pf1.conf",
                "content": "y=1\n",
            })
            .to_string(),
        );
        stream.record_plan_calls(&[call0.clone(), call1.clone()]);
        stream.set_plan_step_status(&call0.id, AiPlanStepStatus::Running, None);
        stream.set_plan_step_status(&call1.id, AiPlanStepStatus::Running, None);
        stream.running_tool = Some("sftp_write_file".to_owned());
        self.ai_panel.streams.insert(conv_id.clone(), stream);

        let session_label = self.tab_trusted_title(session_id);
        let mut receivers = Vec::new();
        let mut senders = Vec::new();
        for (call, path, content) in [
            (call0, "/tmp/pf0.conf", "x=1\n"),
            (call1, "/tmp/pf1.conf", "y=1\n"),
        ] {
            let op = ApprovalOperation::SftpWriteFile {
                session_id: session_id.to_string(),
                session_label: session_label.clone(),
                remote_path: path.to_owned(),
                content: content.to_owned(),
            };
            let risk = assess_approval_risk_with_context(&op, ApprovalContext::default());
            let (tx, rx) = oneshot::channel();
            senders.push((tx, path.to_owned()));
            receivers.push((
                call,
                op,
                ApprovalContext::default(),
                risk,
                None,
                content.to_owned(),
                rx,
            ));
        }
        // Spawn async preflight, then cancel remaining steps BEFORE preflight completes!
        self.ai_spawn_multi_file_preflight_batch(conv_id.clone(), request_id, receivers, cx);
        self.ai_cancel_remaining_plan(&conv_id, cx);
        for (tx, path) in senders {
            let _ = tx.send(Ok(shellune_mcp::McpSftpReadFileResult {
                session_id: session_id.to_string(),
                path,
                content: "old=0\n".to_owned(),
                bytes_read: 6,
                total_bytes: 6,
                truncated: false,
                redacted: false,
            }));
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn ai_seed_multi_file_batch_with_followup_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let call0 = AiToolCall::new(
            "mf_deny_0",
            "read_monitor_metrics",
            serde_json::json!({ "session_id": session_id.to_string() }).to_string(),
        );
        let call1 = AiToolCall::new(
            "mf_deny_1",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/a.conf",
                "content": "a=2\n",
            })
            .to_string(),
        );
        let call2 = AiToolCall::new(
            "mf_deny_2",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/b.conf",
                "content": "b=2\n",
            })
            .to_string(),
        );
        let call3 = AiToolCall::new(
            "mf_deny_3",
            "execute_command",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "command": "systemctl reload nginx",
            })
            .to_string(),
        );
        stream.record_plan_calls(&[call0.clone(), call1.clone(), call2.clone(), call3.clone()]);
        stream.set_plan_step_status(
            &call0.id,
            AiPlanStepStatus::Completed,
            Some("CPU 10%".to_owned()),
        );
        stream.tool_records.push(AiStoredToolRecord {
            tool_name: call0.name,
            target: Some(session_id.to_string()),
            status: "ok".to_owned(),
            input_summary: None,
            result_summary: Some("CPU 10%".to_owned()),
            redacted: false,
            duration_ms: Some(10),
        });
        stream.pending_calls.push_back(call3);
        self.ai_panel.streams.insert(conv_id.clone(), stream);

        let session_label = self.tab_trusted_title(session_id);
        let session_tag = self
            .internal_tool_preflight_terminal(&session_id.to_string(), cx)
            .ok()
            .and_then(|info| info.session_tag);
        let entries = [
            (call1, "/tmp/a.conf", "a=1\n", "a=2\n"),
            (call2, "/tmp/b.conf", "b=1\n", "b=2\n"),
        ]
        .into_iter()
        .map(|(call, path, old, new)| {
            let op = ApprovalOperation::SftpWriteFile {
                session_id: session_id.to_string(),
                session_label: session_label.clone(),
                remote_path: path.to_owned(),
                content: new.to_owned(),
            };
            let risk = assess_approval_risk_with_context(&op, ApprovalContext::default());
            (
                call,
                op,
                ApprovalContext::default(),
                risk,
                session_tag,
                SftpWritePreview::modified(old.to_owned(), new),
            )
        })
        .collect();
        self.ai_present_multi_file_batch(&conv_id, entries, cx);
    }

    #[cfg(test)]
    pub(crate) fn ai_start_and_cancel_single_sftp_preflight_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let call0 = AiToolCall::new(
            "single_pf_0",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": "/tmp/single.conf",
                "content": "v=2\n",
            })
            .to_string(),
        );
        let call1 = AiToolCall::new(
            "single_pf_1",
            "execute_command",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "command": "echo done",
            })
            .to_string(),
        );
        stream.record_plan_calls(&[call0.clone(), call1.clone()]);
        stream.set_plan_step_status(&call0.id, AiPlanStepStatus::Running, None);
        stream.running_tool = Some("sftp_write_file".to_owned());
        stream.pending_calls.push_back(call1);
        self.ai_panel.streams.insert(conv_id.clone(), stream);

        let session_label = self.tab_trusted_title(session_id);
        let op = ApprovalOperation::SftpWriteFile {
            session_id: session_id.to_string(),
            session_label,
            remote_path: "/tmp/single.conf".to_owned(),
            content: "v=2\n".to_owned(),
        };
        let risk = assess_approval_risk_with_context(&op, ApprovalContext::default());
        let (tx, rx) = oneshot::channel();
        self.ai_spawn_single_sftp_preflight(
            conv_id.clone(),
            request_id,
            call0,
            op,
            ApprovalContext::default(),
            risk,
            None,
            "v=2\n".to_owned(),
            rx,
            cx,
        );
        self.ai_cancel_remaining_plan(&conv_id, cx);
        let _ = tx.send(Ok(shellune_mcp::McpSftpReadFileResult {
            session_id: session_id.to_string(),
            path: "/tmp/single.conf".to_owned(),
            content: "v=1\n".to_owned(),
            bytes_read: 4,
            total_bytes: 4,
            truncated: false,
            redacted: false,
        }));
    }

    #[cfg(test)]
    pub(crate) fn ai_present_plan_stream_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.clone(),
            scope,
            Some(session_id),
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        let c1 = AiToolCall::new("plan_c1", "read_monitor_metrics", r#"{"session_id":"s"}"#);
        let c2 = AiToolCall::new("plan_c2", "list_monitor_processes", r#"{"session_id":"s"}"#);
        let c3 = AiToolCall::new(
            "plan_c3",
            "execute_terminal_command",
            r#"{"command":"systemctl restart nginx"}"#,
        );
        stream.record_plan_calls(&[c1.clone(), c2.clone(), c3.clone()]);
        stream.set_plan_step_status(
            "plan_c1",
            AiPlanStepStatus::Completed,
            Some("CPU 12.4%".to_owned()),
        );
        stream.tool_records.push(AiStoredToolRecord {
            tool_name: c1.name,
            target: Some(session_id.to_string()),
            status: "ok".to_owned(),
            input_summary: None,
            result_summary: Some("CPU 12.4%".to_owned()),
            redacted: false,
            duration_ms: Some(15),
        });
        stream.set_plan_step_status("plan_c2", AiPlanStepStatus::AwaitingApproval, None);
        stream.pending_calls.push_back(c3);
        self.ai_panel.streams.insert(conv_id, stream);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_attach_file_bytes_for_test(
        &mut self,
        path: String,
        source: FileContextSource,
        session_label: Option<String>,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) {
        self.attach_file_bytes_to_ai(path, source, session_label, bytes, cx);
    }

    #[cfg(test)]
    pub(crate) fn set_ai_compact_mock_result_for_test(
        &mut self,
        result: Option<Result<String, String>>,
    ) {
        self.ai_compact_mock_result = result;
    }

    #[cfg(test)]
    pub(crate) fn set_ai_compact_busy_for_test(
        &mut self,
        conv_id: &str,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        if busy {
            self.ai_compact_busy.insert(conv_id.to_owned());
        } else {
            self.ai_compact_busy.remove(conv_id);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_apply_compacted_summary_for_test(
        &mut self,
        conv_id: &str,
        split_idx: usize,
        expected_len: usize,
        summary: &str,
        cx: &mut Context<Self>,
    ) {
        self.ai_apply_compacted_summary(conv_id, split_idx, expected_len, summary, cx);
    }

    #[cfg(test)]
    pub(crate) fn ai_seed_active_stream_for_test(&mut self, conv_id: &str) {
        let provider = self.active_ai_provider().cloned().unwrap_or_else(|| {
            AiProviderConfig::new(
                "Test",
                AiProtocol::OpenAiCompatible,
                "http://127.0.0.1:1/v1",
                "test-model",
                false,
                true,
            )
            .expect("test provider")
        });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.to_owned(),
            self.ai_scope_for_conversation(conv_id),
            self.active,
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        self.ai_panel.streams.insert(conv_id.to_owned(), stream);
    }

    #[cfg(test)]
    pub(crate) fn ai_set_ext_mcp_server_muted_for_test(
        &mut self,
        conv_id: &str,
        server_id: ExternalMcpServerId,
        muted: bool,
        cx: &mut Context<Self>,
    ) {
        let entry = self
            .ai_ext_mcp_muted_servers
            .entry(conv_id.to_owned())
            .or_default();
        if muted {
            entry.insert(server_id);
        } else {
            entry.remove(&server_id);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_prepare_external_mcp_tool_for_test(
        &mut self,
        conv_id: &str,
        tool_name: &str,
        args: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let call = AiToolCall {
            id: "test-ext-mcp-call".to_owned(),
            name: tool_name.to_owned(),
            arguments: args.to_string(),
        };
        let provider = self.active_ai_provider().cloned().unwrap_or_else(|| {
            AiProviderConfig::new(
                "Test",
                AiProtocol::OpenAiCompatible,
                "http://127.0.0.1:1/v1",
                "test-model",
                false,
                true,
            )
            .expect("test provider")
        });
        let model = provider.model().to_owned();
        let request_id = self.ai_panel.next_request_id;
        self.ai_panel.next_request_id += 1;
        let mut stream = AiStreamState::new(
            request_id,
            Arc::new(AtomicBool::new(false)),
            conv_id.to_owned(),
            self.ai_scope_for_conversation(conv_id),
            self.active,
            provider,
            model,
            None,
            true,
            String::new(),
            Vec::new(),
        );
        stream.cancel_remaining_requested = true;
        self.ai_panel.streams.insert(conv_id.to_owned(), stream);
        let prev_history_len = self
            .ai_history
            .get(conv_id)
            .map(|c| c.messages.len())
            .unwrap_or(0);
        self.ai_prepare_external_mcp_tool(conv_id, call, args, cx);
        let active_status = self
            .ai_panel
            .streams
            .get(conv_id)
            .and_then(|s| s.tool_records.last())
            .map(|r| r.status.clone());
        self.ai_panel.streams.remove(conv_id);
        if active_status.is_some() {
            return active_status;
        }
        self.ai_history
            .get(conv_id)
            .filter(|c| c.messages.len() > prev_history_len)
            .and_then(|c| c.messages.last())
            .and_then(|m| m.tool_records.last())
            .map(|r| r.status.clone())
    }

    #[cfg(test)]
    pub(crate) fn ai_ext_mcp_session_enabled_for_test(&self) -> bool {
        let conv = self.ai_conversation_id();
        !self.ai_ext_mcp_session_disabled.contains(&conv)
    }

    #[cfg(test)]
    pub(crate) fn ext_mcp_set_status_for_test(
        &mut self,
        server_id: ExternalMcpServerId,
        status: crate::app::mcp_client::ExternalMcpServerStatus,
        cx: &mut Context<Self>,
    ) {
        let rt = self.ext_mcp.runtime_mut(server_id);
        rt.generation = rt.generation.wrapping_add(1);
        rt.status = status;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ai_slash_cmd_for_test(&self, cx: &App) -> Option<String> {
        self.ai_panel.settings_slash_editing.as_ref()?;
        self.ai_panel
            .settings_slash_cmd
            .as_ref()
            .map(|f| f.read(cx).text().to_owned())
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
        } else if editor.fetch_focus.is_focused(window) {
            Some("fetch")
        } else if editor
            .custom_model_input
            .read(cx)
            .focus_handle()
            .is_focused(window)
        {
            Some("extra")
        } else if editor.advanced_focus.is_focused(window) {
            Some("advanced")
        } else {
            editor
                .action_focus
                .iter()
                .position(|f| f.is_focused(window))
                .map(|i| ["test", "cancel", "save"][i])
        }
    }
}

/// Converts up to `MAX_HISTORY_TURNS_SENT` messages from `conv` (optionally
/// stopping before `stop_before`) into wire [`ChatMessage`] turns, replaying
/// in-memory attached context chips keyed by stable `(conversation_id, message_id)` (R4).
/// The shell's name as the model knows it: the program's file name without a
/// directory or a Windows extension (`/bin/zsh` → `zsh`, `pwsh.exe` → `pwsh`).
fn shell_display_name(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).trim();
    let name = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    name.to_owned()
}

/// The operating system this build runs on, as the model is told it (R3).
const fn local_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Unix"
    }
}

/// A failed inline request's reason, short enough for one line of the card (R3).
fn short_inline_reason(reason: &str) -> String {
    const MAX: usize = 160;
    let line = reason.lines().next().unwrap_or("").trim();
    let mut chars = line.chars();
    let short: String = chars.by_ref().take(MAX).collect();
    if chars.next().is_some() {
        format!("{short}\u{2026}")
    } else {
        short
    }
}

/// Chooses the split boundary for `Summarize & compact` so that the compacted
/// conversation `[User(prefix), Assistant(summary), ...messages[split_idx..]]`
/// always starts with a `User` turn and preserves strict `User`/`Assistant`
/// alternation on both even and odd transcripts (R8).
fn ai_compact_split_index(messages: &[AiHistoryMessage]) -> Option<usize> {
    if messages.len() < 2 {
        return None;
    }
    let keep_recent = (messages.len() / 2).clamp(1, MAX_HISTORY_TURNS_SENT / 2);
    let raw_split = messages.len().saturating_sub(keep_recent).max(1);
    if let Some(offset) = messages[raw_split..]
        .iter()
        .position(|m| m.role == AiMessageRole::User)
    {
        return Some(raw_split + offset);
    }
    if let Some(pos) = messages[1..raw_split]
        .iter()
        .rposition(|m| m.role == AiMessageRole::User)
    {
        return Some(1 + pos);
    }
    Some(messages.len())
}

fn build_chat_history(
    conv: Option<&shellune_storage::AiConversation>,
    stop_before: Option<usize>,
    turn_contexts: &std::collections::HashMap<(String, u64), ExplicitContext>,
    redact: bool,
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
            let msg_id = conv.message_id_at(msg_idx).unwrap_or(msg_idx as u64);
            match msg.role {
                AiMessageRole::User => {
                    let ctx = turn_contexts
                        .get(&(conv.id.clone(), msg_id))
                        .filter(|ctx| !ctx.is_empty());
                    let wire = ctx
                        .map(|ctx| assemble_user_prompt(&msg.content, ctx, redact))
                        .unwrap_or_else(|| msg.content.clone());
                    let images = ctx.map(ExplicitContext::images).unwrap_or_default();
                    ChatMessage::user(wire).with_images(images)
                }
                AiMessageRole::Assistant => ChatMessage::assistant(msg.content.clone()),
            }
        })
        .collect()
}

fn json_opt_str(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn json_req_str(args: &serde_json::Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument: {key}"))
}

fn json_opt_usize(args: &serde_json::Value, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

fn json_str_vec(args: &serde_json::Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_host_id(raw: &str) -> Option<HostId> {
    uuid::Uuid::parse_str(raw.trim())
        .ok()
        .map(HostId::from_uuid)
}

fn parse_ai_note_scope(raw: &str) -> Result<NoteScope, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("global") {
        return Ok(NoteScope::Global);
    }
    if let Some(host_str) = trimmed.strip_prefix("host:") {
        let host_id =
            parse_host_id(host_str).ok_or_else(|| format!("invalid host scope: {trimmed}"))?;
        return Ok(NoteScope::Host { host_id });
    }
    if let Some(group_str) = trimmed.strip_prefix("group:") {
        let group_path = GroupPath::parse(group_str.trim())
            .map_err(|err| format!("invalid group scope: {err}"))?;
        return Ok(NoteScope::Group { group_path });
    }
    Err(format!("unsupported note scope: {trimmed}"))
}

fn truncate_tool_summary(text: &str) -> String {
    const MAX_CHARS: usize = 1_600;
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn ai_serialized_tool_result(
    result: serde_json::Result<String>,
    status: &'static str,
) -> (String, &'static str) {
    match result {
        Ok(json) => (json, status),
        Err(_) => ("Failed to serialize tool result".to_owned(), "error"),
    }
}

fn ai_editable_payload_text(op: &ApprovalOperation) -> Option<String> {
    match op {
        ApprovalOperation::InsertTerminalText { text, .. } => Some(text.clone()),
        ApprovalOperation::ExecuteTerminalCommand { command, .. } => Some(command.clone()),
        ApprovalOperation::CreateNote { body, .. } | ApprovalOperation::UpdateNote { body, .. } => {
            Some(body.clone())
        }
        ApprovalOperation::AppendNote { addition, .. } => Some(addition.clone()),
        ApprovalOperation::SftpWriteFile { content, .. } => Some(content.clone()),
        ApprovalOperation::ConnectHost { .. }
        | ApprovalOperation::SftpUploadFile { .. }
        | ApprovalOperation::SftpDownloadFile { .. }
        | ApprovalOperation::SftpDeletePath { .. }
        | ApprovalOperation::SftpRenamePath { .. } => None,
    }
}

fn ai_apply_edited_payload(op: &ApprovalOperation, edited: &str) -> ApprovalOperation {
    let mut cloned = op.clone();
    match &mut cloned {
        ApprovalOperation::InsertTerminalText { text, .. } => *text = edited.to_owned(),
        ApprovalOperation::ExecuteTerminalCommand { command, .. } => *command = edited.to_owned(),
        ApprovalOperation::CreateNote { body, .. } | ApprovalOperation::UpdateNote { body, .. } => {
            *body = edited.to_owned()
        }
        ApprovalOperation::AppendNote { addition, .. } => *addition = edited.to_owned(),
        ApprovalOperation::SftpWriteFile { content, .. } => *content = edited.to_owned(),
        _ => {}
    }
    cloned
}

/// What a pending approval acts on, as its card and its transcript record name it.
fn ai_pending_target_label(op: &AiPendingOperation) -> String {
    match op {
        AiPendingOperation::Write(operation) => ai_operation_target_label(operation),
        AiPendingOperation::Read { session_label, .. } => session_label.clone(),
        AiPendingOperation::ExternalMcp {
            server_name,
            raw_tool_name,
            ..
        } => format!("{server_name} · {raw_tool_name}"),
    }
}

/// Transcript status of a tool call the tool policy refused (R4).
pub(super) const AI_TOOL_STATUS_POLICY_DENIED: &str = "policy_denied";

fn ai_operation_target_label(op: &ApprovalOperation) -> String {
    match op {
        ApprovalOperation::InsertTerminalText { session_label, .. }
        | ApprovalOperation::ExecuteTerminalCommand { session_label, .. } => session_label.clone(),
        ApprovalOperation::CreateNote { title, scope, .. } => format!("{title} ({scope})"),
        ApprovalOperation::UpdateNote { note_title, .. }
        | ApprovalOperation::AppendNote { note_title, .. } => note_title.clone(),
        ApprovalOperation::ConnectHost { .. } => op.target_label(),
        ApprovalOperation::SftpWriteFile {
            session_label,
            remote_path,
            ..
        }
        | ApprovalOperation::SftpDeletePath {
            session_label,
            remote_path,
            ..
        } => format!("{session_label}:{remote_path}"),
        ApprovalOperation::SftpUploadFile {
            session_label,
            local_path,
            remote_path,
            ..
        } => format!("{local_path} -> {session_label}:{remote_path}"),
        ApprovalOperation::SftpDownloadFile {
            session_label,
            remote_path,
            local_path,
            ..
        } => format!("{session_label}:{remote_path} -> {local_path}"),
        ApprovalOperation::SftpRenamePath {
            session_label,
            from_path,
            to_path,
            ..
        } => format!("{session_label}:{from_path} -> {to_path}"),
    }
}

fn ai_operation_payload_preview(op: &ApprovalOperation) -> String {
    match op {
        ApprovalOperation::InsertTerminalText { text, .. } => text.clone(),
        ApprovalOperation::ExecuteTerminalCommand { command, .. } => command.clone(),
        ApprovalOperation::CreateNote { title, body, .. }
        | ApprovalOperation::UpdateNote { title, body, .. } => format!("# {title}\n{body}"),
        ApprovalOperation::AppendNote { addition, .. } => addition.clone(),
        ApprovalOperation::ConnectHost { host_name, .. } => format!("connect_host: {host_name}"),
        ApprovalOperation::SftpWriteFile {
            remote_path,
            content,
            ..
        } => format!("{remote_path}\n{content}"),
        ApprovalOperation::SftpUploadFile {
            local_path,
            remote_path,
            ..
        } => format!("upload {local_path} -> {remote_path}"),
        ApprovalOperation::SftpDownloadFile {
            remote_path,
            local_path,
            ..
        } => format!("download {remote_path} -> {local_path}"),
        ApprovalOperation::SftpDeletePath {
            remote_path,
            recursive,
            ..
        } => {
            if *recursive {
                format!("delete -r {remote_path}")
            } else {
                format!("delete {remote_path}")
            }
        }
        ApprovalOperation::SftpRenamePath {
            from_path, to_path, ..
        } => format!("rename {from_path} -> {to_path}"),
    }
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

/// The mark the tests find on the message the keyboard is on.
fn ai_keyboard_mark(idx: usize) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_0()
        .debug_selector(move || format!("ai.msg.{idx}.keyboard"))
}

/// The tooltip of a message's header: when it was sent or arrived, as a full date and
/// time in the local time zone (R7). A message without a time has none.
fn ai_message_stamp(msg: &AiHistoryMessage, locale: copy::Locale) -> Option<String> {
    (msg.created_unix > 0).then(|| {
        let ux = copy::ai_ux::ai_ux_for(locale);
        let template = if msg.role == AiMessageRole::Assistant {
            ux.msg_replied_at
        } else {
            ux.msg_sent_at
        };
        copy::fill(
            template,
            &[(
                "when",
                &copy::ai_ux::local_date_time(msg.created_unix, locale),
            )],
        )
    })
}

/// The date sections of the conversation list (R12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiHistoryGroup {
    Today,
    Yesterday,
    /// The five days before yesterday, so the three newest sections span a week.
    Week,
    Earlier,
}

impl AiHistoryGroup {
    /// The section's key, as its selector names it.
    fn key(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Yesterday => "yesterday",
            Self::Week => "week",
            Self::Earlier => "earlier",
        }
    }

    /// The section's heading.
    fn heading(self, locale: copy::Locale) -> &'static str {
        let ux = copy::ai_ux::ai_ux_for(locale);
        match self {
            Self::Today => ux.history_today,
            Self::Yesterday => ux.history_yesterday,
            Self::Week => ux.history_week,
            Self::Earlier => ux.history_earlier,
        }
    }

    /// The section of a conversation last updated on local `day`, read on `today`.
    /// A day ahead of today (a clock set back) is today; an unknown time is earlier.
    fn of(updated_unix: u64, day: i64, today: i64) -> Self {
        if updated_unix == 0 {
            return Self::Earlier;
        }
        match today - day {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=6 => Self::Week,
            _ => Self::Earlier,
        }
    }
}

/// Splits a newest-first list of update times into its date sections: each section
/// with the range of rows under it, in order, an empty section left out. `day_of`
/// reads the calendar day of a moment, `today` is the day the list is read on (R12).
fn ai_history_sections(
    updated_newest_first: &[u64],
    today: i64,
    day_of: impl Fn(u64) -> i64,
) -> Vec<(AiHistoryGroup, std::ops::Range<usize>)> {
    let mut sections: Vec<(AiHistoryGroup, std::ops::Range<usize>)> = Vec::new();
    for (row, &updated) in updated_newest_first.iter().enumerate() {
        let group = AiHistoryGroup::of(updated, day_of(updated), today);
        match sections.last_mut() {
            Some((last, range)) if *last == group => range.end = row + 1,
            _ => sections.push((group, row..row + 1)),
        }
    }
    sections
}

/// A failed follow-up ends in a user turn. The previous reply is then history,
/// even though it is still the last assistant entry.
fn latest_assistant_index(messages: &[AiHistoryMessage]) -> Option<usize> {
    let (last, earlier) = messages.split_last()?;
    (last.role == AiMessageRole::Assistant).then_some(earlier.len())
}

/// Which messages show their relative time: the first does, and each later one only
/// when it reads differently from the one before, so a burst of messages is not a
/// column of "just now" (R7).
fn ai_times_shown(messages: &[AiHistoryMessage], now: u64, locale: copy::Locale) -> Vec<bool> {
    let mut previous: Option<String> = None;
    messages
        .iter()
        .map(|msg| {
            if msg.created_unix == 0 {
                return false;
            }
            let label = copy::relative_time(msg.created_unix, now, locale);
            let shown = previous.as_deref() != Some(label.as_str());
            previous = Some(label);
            shown
        })
        .collect()
}

/// Questions display verbatim text, including Markdown syntax. Count only the
/// text the reader can select on each side of the exchange.
fn ai_find_count(message: &AiHistoryMessage, query: &str) -> usize {
    if message.role == AiMessageRole::User {
        find_matches_in_text(&message.content, query).len()
    } else {
        count_markdown_find_matches(&parse_markdown_cached(&message.content), query)
    }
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

/// Give Taffy a definite width for wrapping. Pure intrinsic sizing collapses
/// some CJK questions to a character per line. The window caches shaped lines;
/// large pasted transcripts can use the full available width without a second
/// layout pass over their contents.
fn question_width(window: &Window, text: &str, metrics: Metrics) -> Option<gpui::Pixels> {
    if text.is_empty() || text.len() > 384 {
        return None;
    }
    let style = window.text_style();
    let width = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let run = style.to_run(line.len());
            window
                .text_system()
                .layout_line(line, metrics.body_size(), &[run], None)
                .width
        })
        .max()?;
    let inset = metrics.scale(spacing::SNUG) + px(AI_FRAME_BORDER);
    Some(width.ceil() + inset * 2.0 + px(AI_TEXT_ROUNDING))
}

/// A reply can use the whole reading column. Let short questions take their
/// natural width, with a cap to keep long prompts distinct from answers.
fn ai_bubble(is_assistant: bool, metrics: Metrics) -> Div {
    let bubble = div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE));
    if is_assistant {
        bubble.w_full()
    } else {
        bubble
            .w(relative(AI_BUBBLE_SHARE))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::LARGE))
            .rounded_br(px(radius::SMALL))
            .bg(theme::faded(theme::swatch(palette::ACCENT_TINT), 0.8))
            .border_1()
            .border_color(gpui::transparent_black())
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

/// Zero-allocation equivalent of `haystack.to_ascii_lowercase().contains(needle_lower)`
/// where `needle_lower` is already ASCII-lowercased (R13).
fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    let needle = needle_lower.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack.as_bytes().windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(h, n)| h.to_ascii_lowercase() == *n)
    })
}

#[cfg(test)]
mod note_title_tests {
    use std::collections::HashMap;

    use shellune_ai::{ContextChip, ExplicitContext};
    use shellune_mcp::{ApprovalContext, ApprovalOperation, assess_approval_risk_with_context};
    use shellune_storage::{AiConversation, AiHistoryBook, AiHistoryMessage};

    use super::{
        ai_apply_edited_payload, ai_editable_payload_text, ai_suggested_note_title,
        build_chat_history, parse_ai_note_scope,
    };
    use crate::app::ai::ai_approval_requires_explicit_gate;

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

    #[test]
    fn build_chat_history_uses_stable_message_ids_past_200_and_omits_synthetic_chip_labels() {
        let mut book = AiHistoryBook::new();
        let mut turn_contexts = HashMap::new();
        for i in 0..205u64 {
            book.push_message(
                "thread:stable",
                None,
                AiHistoryMessage::user(format!("turn {i}"), 1_000 + i),
            );
        }
        // Push one chip-only user turn (empty content) and attach a real selection chip by stable id.
        book.push_message(
            "thread:stable",
            None,
            AiHistoryMessage::user("", 2_000).with_context_labels(["Selection (2 lines)"]),
        );
        let conv = book.get("thread:stable").expect("conv");
        let last_idx = conv.messages.len() - 1;
        let last_id = conv.message_id_at(last_idx).expect("stable id");
        assert!(
            last_id >= 205,
            "stable id survives 200-message drain: {last_id}"
        );
        turn_contexts.insert(
            ("thread:stable".to_owned(), last_id),
            ExplicitContext::new().with_chip(ContextChip::SelectedTerminalText {
                label: Some("prod".to_owned()),
                text: "OOM killer invoked".to_owned(),
                unredacted: false,
            }),
        );

        let wire = build_chat_history(Some(conv), None, &turn_contexts, true);
        let last_wire = wire.last().expect("last wire message");
        assert!(last_wire.content.contains("OOM killer invoked"));
        assert!(
            !last_wire.content.contains("User request:"),
            "chip-only turn must not inject synthetic User request label: {}",
            last_wire.content
        );
    }

    #[test]
    fn edited_approval_payload_re_evaluates_risk_up_to_high_risk_gate() {
        let safe_op = ApprovalOperation::ExecuteTerminalCommand {
            session_id: "s1".to_owned(),
            session_label: "web-01".to_owned(),
            command: "ls -la /var/log".to_owned(),
        };
        assert_eq!(
            ai_editable_payload_text(&safe_op).as_deref(),
            Some("ls -la /var/log")
        );
        let initial_risk = assess_approval_risk_with_context(&safe_op, ApprovalContext::default());
        assert!(!ai_approval_requires_explicit_gate(&initial_risk));

        let edited_op = ai_apply_edited_payload(&safe_op, "rm -rf /var/log/*");
        let edited_risk = assess_approval_risk_with_context(&edited_op, ApprovalContext::default());
        assert!(
            ai_approval_requires_explicit_gate(&edited_risk),
            "editing a safe command into a destructive command must immediately upgrade to high-risk gate"
        );
    }

    #[test]
    fn parse_ai_note_scope_handles_global_host_and_group() {
        assert_eq!(
            parse_ai_note_scope("global"),
            Ok(shellune_core::NoteScope::Global)
        );
        let host_id = shellune_core::HostId::new();
        assert_eq!(
            parse_ai_note_scope(&format!("host:{host_id}")),
            Ok(shellune_core::NoteScope::Host { host_id })
        );
        assert!(parse_ai_note_scope("group:prod/web").is_ok());
        assert!(parse_ai_note_scope("host:not-a-uuid").is_err());

        let _ = AiConversation {
            id: String::new(),
            scope: None,
            title: None,
            provider_id: None,
            model: None,
            assistant_mode: None,
            next_message_id: 0,
            updated_unix: 0,
            messages: Vec::new(),
        };
    }

    #[test]
    fn ascii_case_insensitive_search_matches_allocating_lowercase() {
        for (haystack, needle) in [
            ("Nginx 502 Bad Gateway", "bad gateway"),
            ("检查 NGINX 配置", "nginx"),
            ("检查 NGINX 配置", "配置"),
            ("short", "longer-needle"),
            ("anything", ""),
            ("", "x"),
            ("UTF-8 🚀 Docker", "docker"),
        ] {
            let expected = haystack.to_ascii_lowercase().contains(needle);
            assert_eq!(
                super::contains_ascii_case_insensitive(haystack, needle),
                expected,
                "mismatch for ({haystack:?}, {needle:?})"
            );
        }
    }
}
