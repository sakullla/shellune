//! The pane's inline command generator (R3).
//!
//! Cmd+I on macOS, Ctrl+I elsewhere, opens a small card over the grid, anchored to
//! the row the shell's cursor is on: the user writes what they want in their own
//! words, the window asks the model once - a single request outside any assistant
//! conversation - and the card shows the command, one sentence about it and its
//! risk. "Insert at cursor" (Enter) types the command at the shell's cursor without
//! running it; "Run" always goes through the run confirmation. Escape closes the card
//! and cancels a request still out, and the command line is left as it was.
//!
//! The card is drawn beside the grid, not inside it, so while its field has the
//! keyboard no terminal shortcut and no keystroke reaches the program: a character
//! typed is the field's, and Cmd/Ctrl+C and V copy and paste in the field.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, KeyDownEvent, MouseButton, SharedString, Window, div, px};
use shellune_ai::InlineCommandRisk;

use super::{GRID_MARGIN_LEFT, GRID_MARGIN_TOP, PaneRequest, TerminalPane, monospace_family};
use crate::app::components::{self, Variant};
use crate::app::copy::terminal_linkage_ux::{TerminalLinkageStrings, terminal_linkage_for};
use crate::app::icons::Icon;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette as shell_palette, spacing};

/// The widest the card is drawn, in logical pixels before zoom.
const INLINE_AI_MAX_WIDTH: f32 = 640.0;

/// A command the model proposed, with the risk the card shows (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineAiSuggestion {
    /// The command line, inserted or run only when the user says so.
    pub command: String,
    /// One sentence about what it does.
    pub explanation: String,
    /// The higher of the model's own verdict and the local risk scan.
    pub risk: InlineCommandRisk,
}

/// Why a request produced no command (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineAiFailure {
    /// No provider is configured: the card offers the AI settings.
    NoProvider,
    /// The provider's API key is in a vault that is locked.
    VaultLocked,
    /// The model answered, but not with the JSON the card needs.
    Unusable,
    /// The request itself failed; the reason is short and already redacted.
    Failed(String),
}

/// What the card is doing (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineAiPhase {
    /// The user is writing the request.
    Editing,
    /// The request is with the model.
    Generating,
    /// The model proposed a command.
    Result(InlineAiSuggestion),
    /// The request failed; the command line was not touched.
    Error(InlineAiFailure),
}

/// The open card.
pub(super) struct InlineAi {
    field: Entity<TextField>,
    phase: InlineAiPhase,
    /// The request the current phase answers, as sent.
    asked: String,
    /// Opt-in flag to include redacted last 30 lines of terminal output with the prompt.
    include_recent_output: bool,
    /// The identifier of the request out or answered; a late answer to an older one
    /// is dropped.
    request: u64,
    /// Set to stop the request still out.
    cancel: Option<Arc<AtomicBool>>,
}

impl InlineAi {
    fn cancel_request(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Combines the model's risk with the local scanner's verdict on `command` (R3): the
/// higher of the two, so a destructive command is never shown as safer than the scan
/// says, whatever the model claimed.
#[must_use]
pub fn inline_command_risk(model: InlineCommandRisk, command: &str) -> InlineCommandRisk {
    let scanned = shellune_mcp::assess_approval_risk(
        &shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: String::new(),
            session_label: String::new(),
            command: command.to_owned(),
        },
    );
    if scanned.is_high() {
        InlineCommandRisk::High
    } else {
        model
    }
}

/// Where the card stands in the grid's frame (R3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum InlineAnchor {
    /// Its top edge, measured from the frame's top: under the cursor's row.
    Below(f32),
    /// Its bottom edge, measured from the frame's bottom: over the cursor's row.
    Above(f32),
}

/// Places the card under the cursor's row when `estimate` fits there, over it when
/// it does not and the room above is larger, and otherwise as low as it fits.
///
/// `row_top` is the top of the cursor's row in the frame, `row_height` its height.
#[must_use]
pub(super) fn inline_ai_anchor(
    frame_height: f32,
    row_top: f32,
    row_height: f32,
    estimate: f32,
    inset: f32,
) -> InlineAnchor {
    let below = row_top + row_height + inset * 0.5;
    if below + estimate <= frame_height - inset {
        return InlineAnchor::Below(below);
    }
    let above_edge = row_top - inset * 0.5;
    if above_edge - estimate >= inset || above_edge > frame_height - below {
        return InlineAnchor::Above((frame_height - above_edge).max(inset));
    }
    InlineAnchor::Below((frame_height - inset - estimate).max(inset).min(below))
}

impl TerminalPane {
    /// Whether the shortcut opens the card here (R3): the assistant is on, the session
    /// takes input, no full-screen program owns the screen and the find bar does not
    /// hold the keyboard. Where it cannot, the chord is the program's.
    pub(super) fn inline_ai_available(&self) -> bool {
        self.ai_enabled
            && self.state.accepts_input()
            && !self.alternate_screen()
            && !self.search_captures_keyboard()
            && !self.inband_running()
    }

    /// Whether the card is open.
    pub(super) fn inline_ai_open(&self) -> bool {
        self.inline_ai.is_some()
    }

    /// Opens the card, or gives its field the keyboard back when it is open (R3).
    pub(super) fn open_inline_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(inline) = &self.inline_ai {
            let focus = inline.field.read(cx).focus_handle().clone();
            window.focus(&focus);
            return;
        }
        let strings = terminal_linkage_for(self.locale);
        let pane = cx.entity().downgrade();
        let field = cx.new(|cx| {
            let mut field = TextField::new(strings.inline_placeholder, cx);
            field.on_submit(move |text, window, app| {
                let _ = pane.update(app, |pane, cx| pane.inline_ai_submit(&text, window, cx));
                // The request stays in the field, so it can be edited and asked again.
                false
            });
            field
        });
        let focus = field.read(cx).focus_handle().clone();
        self.failure_hint = None;
        self.inline_ai = Some(InlineAi {
            field,
            phase: InlineAiPhase::Editing,
            asked: String::new(),
            include_recent_output: false,
            request: 0,
            cancel: None,
        });
        window.focus(&focus);
        cx.notify();
    }

    /// Enter in the field: insert the proposed command when the request is the one
    /// it answers, otherwise ask (again) for what the field now says (R3).
    fn inline_ai_submit(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inline) = &self.inline_ai else {
            return;
        };
        let request = text.trim();
        if request.is_empty() {
            return;
        }
        match &inline.phase {
            InlineAiPhase::Result(_) if inline.asked == request => {
                self.insert_inline_command(window, cx);
            }
            InlineAiPhase::Generating if inline.asked == request => {}
            _ => self.ask_inline(request.to_owned(), cx),
        }
    }

    /// Sends `request` to the window for one answer, replacing any request still out.
    fn ask_inline(&mut self, request: String, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        self.inline_ai_next = self.inline_ai_next.wrapping_add(1);
        let id = self.inline_ai_next;
        let Some(inline) = &mut self.inline_ai else {
            return;
        };
        inline.cancel_request();
        let cancel = Arc::new(AtomicBool::new(false));
        inline.cancel = Some(Arc::clone(&cancel));
        inline.request = id;
        inline.asked = request.clone();
        let include_recent_output = inline.include_recent_output;
        inline.phase = InlineAiPhase::Generating;
        cx.emit(PaneRequest::InlineAiGenerate {
            id,
            prompt: request,
            include_recent_output,
            cancel,
        });
        cx.notify();
    }

    /// Asks again for the request the card last sent (Regenerate, Retry).
    fn regenerate_inline(&mut self, cx: &mut Context<Self>) {
        let Some(inline) = &self.inline_ai else {
            return;
        };
        let request = if inline.asked.is_empty() {
            inline.field.read(cx).text().trim().to_owned()
        } else {
            inline.asked.clone()
        };
        if !request.is_empty() {
            self.ask_inline(request, cx);
        }
    }

    /// The window's answer to request `id` (R3). An answer to a request that was
    /// replaced or cancelled is dropped.
    pub fn inline_ai_finished(
        &mut self,
        id: u64,
        outcome: Result<InlineAiSuggestion, InlineAiFailure>,
        cx: &mut Context<Self>,
    ) {
        let Some(inline) = &mut self.inline_ai else {
            return;
        };
        if inline.request != id || inline.phase != InlineAiPhase::Generating {
            return;
        }
        inline.cancel = None;
        inline.phase = match outcome {
            Ok(suggestion) => InlineAiPhase::Result(suggestion),
            Err(failure) => InlineAiPhase::Error(failure),
        };
        cx.notify();
    }

    /// Closes the card, cancelling a request still out; the command line is not
    /// touched. With a window the keyboard goes back to the grid.
    pub(super) fn close_inline_ai(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(mut inline) = self.inline_ai.take() else {
            return;
        };
        inline.cancel_request();
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// Types the proposed command at the shell's cursor without running it (R3).
    fn insert_inline_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(InlineAiPhase::Result(suggestion)) =
            self.inline_ai.as_ref().map(|inline| inline.phase.clone())
        else {
            return;
        };
        self.close_inline_ai(Some(window), cx);
        let _ = self.stage_command_confirmed(&suggestion.command, false, false, cx);
    }

    /// Runs the proposed command, always through the run confirmation (R3): no risk
    /// level, low included, skips it.
    fn run_inline_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(InlineAiPhase::Result(suggestion)) =
            self.inline_ai.as_ref().map(|inline| inline.phase.clone())
        else {
            return;
        };
        self.close_inline_ai(Some(window), cx);
        let _ = self.stage_command_confirmed(&suggestion.command, true, true, cx);
    }

    /// Escalates the current inline prompt (and optional recent output) into the AI chat panel.
    fn escalate_inline_to_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inline) = &self.inline_ai else {
            return;
        };
        let prompt = {
            let typed = inline.field.read(cx).text().trim().to_owned();
            if typed.is_empty() {
                inline.asked.clone()
            } else {
                typed
            }
        };
        let include_recent_output = inline.include_recent_output;
        self.close_inline_ai(Some(window), cx);
        cx.emit(PaneRequest::InlineAiEscalate {
            prompt,
            include_recent_output,
        });
    }

    /// The keys the card answers itself while its field has the keyboard: Escape
    /// closes it, and Cmd/Ctrl+Enter runs the proposed command (confirmation-gated).
    fn inline_ai_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "escape" && keystroke.modifiers.number_of_modifiers() == 0 {
            self.close_inline_ai(Some(window), cx);
            cx.stop_propagation();
        } else if keystroke.key == "enter"
            && keystroke.modifiers.number_of_modifiers() == 1
            && keystroke.modifiers.secondary()
            && self
                .inline_ai
                .as_ref()
                .is_some_and(|inline| matches!(inline.phase, InlineAiPhase::Result(_)))
        {
            self.run_inline_command(window, cx);
            cx.stop_propagation();
        }
    }

    /// A key that reached the grid while the card is open: Escape closes it, any
    /// other key gives the field the keyboard back rather than reaching the shell.
    pub(super) fn inline_ai_grid_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" {
            self.close_inline_ai(Some(window), cx);
        } else if let Some(inline) = &self.inline_ai {
            let focus = inline.field.read(cx).focus_handle().clone();
            window.focus(&focus);
        }
    }

    /// The card's phase and the request it answers, while it is open.
    #[cfg(test)]
    pub fn inline_ai_for_test(&self) -> Option<(InlineAiPhase, String)> {
        self.inline_ai
            .as_ref()
            .map(|inline| (inline.phase.clone(), inline.asked.clone()))
    }

    /// The card's request field, while it is open.
    #[cfg(test)]
    pub fn inline_ai_field_for_test(&self) -> Option<Entity<TextField>> {
        self.inline_ai.as_ref().map(|inline| inline.field.clone())
    }

    /// The card over the grid, anchored to the cursor's row (R3).
    pub(super) fn inline_ai_card(
        &self,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let inline = self.inline_ai.as_ref()?;
        let strings = terminal_linkage_for(self.locale);
        let (frame_width, frame_height) = self.overlay_frame_size(metrics);
        let cell = self.cell.sanitized();
        let row = self.core.visible_cursor().map_or(0, |cursor| cursor.row);
        let inset = f32::from(metrics.scale(spacing::TIGHT));
        let left = f32::from(metrics.scale(GRID_MARGIN_LEFT));
        let row_top = f32::from(metrics.scale(GRID_MARGIN_TOP)) + row as f32 * cell.height;
        let hit = f32::from(metrics.hit_target());
        let estimate = match inline.phase {
            InlineAiPhase::Result(_) => hit * 5.0,
            InlineAiPhase::Error(_) => hit * 3.5,
            InlineAiPhase::Editing | InlineAiPhase::Generating => hit * 2.5,
        };
        let anchor = inline_ai_anchor(frame_height, row_top, cell.height, estimate, inset);
        let width = (frame_width - left - inset)
            .min(f32::from(metrics.scale(INLINE_AI_MAX_WIDTH)))
            .max(0.0);

        let header = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .child(div().flex_none().child(crate::app::icons::icon(
                Icon::Sparkle,
                metrics.small_icon_size(),
                Tone::Accent.text(),
            )))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "terminal.inline_ai.field".to_owned())
                    .child(inline.field.clone()),
            )
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .flex_none()
                    .id("terminal.inline_ai.close")
                    .debug_selector(|| "terminal.inline_ai.close".to_owned())
                    .tooltip(components::tooltip(SharedString::from(format!(
                        "{} (Esc)",
                        strings.inline_cancel
                    ))))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_inline_ai(Some(window), cx);
                    })),
            );

        let include_output = inline.include_recent_output;
        let output_toggle = components::compact_button(
            strings.inline_include_output,
            if include_output {
                Variant::Secondary
            } else {
                Variant::Ghost
            },
            metrics,
        )
        .flex_none()
        .id("terminal.inline_ai.include_output")
        .debug_selector(|| "terminal.inline_ai.include_output".to_owned())
        .tooltip(components::tooltip(strings.inline_include_output_hint))
        .when(include_output, |btn| {
            btn.bg(theme::swatch(shell_palette::ACCENT_TINT))
                .text_color(theme::swatch(shell_palette::ACCENT_ON_TINT))
        })
        .on_click(cx.listener(|this, _event, _window, cx| {
            if let Some(inline) = &mut this.inline_ai {
                inline.include_recent_output = !inline.include_recent_output;
                cx.notify();
            }
        }));

        let body: AnyElement = match &inline.phase {
            InlineAiPhase::Editing => div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .min_w_0()
                .child(
                    caption(strings.inline_hint, metrics)
                        .debug_selector(|| "terminal.inline_ai.hint".to_owned()),
                )
                .child(output_toggle)
                .into_any_element(),
            InlineAiPhase::Generating => div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .min_w_0()
                .debug_selector(|| "terminal.inline_ai.generating".to_owned())
                .child(components::loading_indicator(metrics))
                .child(caption(strings.inline_generating, metrics).flex_1())
                .child(
                    components::compact_button(strings.inline_cancel, Variant::Ghost, metrics)
                        .flex_none()
                        .id("terminal.inline_ai.cancel")
                        .debug_selector(|| "terminal.inline_ai.cancel".to_owned())
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.close_inline_ai(Some(window), cx);
                        })),
                )
                .into_any_element(),
            InlineAiPhase::Result(suggestion) => {
                self.inline_result(suggestion, strings, metrics, cx)
            }
            InlineAiPhase::Error(failure) => self.inline_error(failure, strings, metrics, cx),
        };

        let card = components::popover_surface()
            .id("terminal.inline_ai")
            .debug_selector(|| "terminal.inline_ai".to_owned())
            .absolute()
            .left(px(left))
            .w(px(width))
            .max_h(px((frame_height - inset * 2.0).max(0.0)))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::SNUG))
            .text_size(metrics.body_size())
            .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
            // A click in the card is the card's, never a selection in the grid under it.
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.inline_ai_key(event, window, cx);
            }))
            .child(header)
            .child(body);
        let card = match anchor {
            InlineAnchor::Below(top) => card.top(px(top)),
            InlineAnchor::Above(bottom) => card.bottom(px(bottom)),
        };
        Some(card.into_any_element())
    }

    fn inline_result(
        &self,
        suggestion: &InlineAiSuggestion,
        strings: &'static TerminalLinkageStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (risk_label, tone, risk_id) = match suggestion.risk {
            InlineCommandRisk::Low => (strings.inline_risk_low, Tone::Positive, "low"),
            InlineCommandRisk::Medium => (strings.inline_risk_medium, Tone::Warning, "medium"),
            InlineCommandRisk::High => (strings.inline_risk_high, Tone::Danger, "high"),
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(metrics.scale(spacing::HAIRLINE))
            .min_w_0()
            .child(
                components::compact_button(strings.inline_cancel, Variant::Ghost, metrics)
                    .id("terminal.inline_ai.cancel")
                    .debug_selector(|| "terminal.inline_ai.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_inline_ai(Some(window), cx);
                    })),
            )
            .child(
                components::compact_button(strings.inline_open_chat, Variant::Ghost, metrics)
                    .id("terminal.inline_ai.open_chat")
                    .debug_selector(|| "terminal.inline_ai.open_chat".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.escalate_inline_to_chat(window, cx);
                    })),
            )
            .child(
                components::compact_button(strings.inline_regenerate, Variant::Ghost, metrics)
                    .id("terminal.inline_ai.regenerate")
                    .debug_selector(|| "terminal.inline_ai.regenerate".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.regenerate_inline(cx);
                    })),
            )
            .child(
                components::compact_button(strings.inline_run, Variant::Secondary, metrics)
                    .id("terminal.inline_ai.run")
                    .debug_selector(|| "terminal.inline_ai.run".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.run_inline_command(window, cx);
                    })),
            )
            .child(
                components::compact_button(strings.inline_insert, Variant::Primary, metrics)
                    .id("terminal.inline_ai.insert")
                    .debug_selector(|| "terminal.inline_ai.insert".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.insert_inline_command(window, cx);
                    })),
            );
        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .debug_selector(|| "terminal.inline_ai.result".to_owned())
            .child(
                div()
                    .debug_selector(|| "terminal.inline_ai.command".to_owned())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(theme::radius::MEDIUM))
                    .bg(theme::swatch(shell_palette::SURFACE_SUNKEN))
                    .font_family(monospace_family())
                    .whitespace_normal()
                    .min_w_0()
                    .child(SharedString::from(suggestion.command.clone())),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        components::chip(risk_label, tone, metrics)
                            .debug_selector(move || format!("terminal.inline_ai.risk.{risk_id}")),
                    )
                    .child(
                        caption(&suggestion.explanation, metrics)
                            .flex_1()
                            .debug_selector(|| "terminal.inline_ai.explanation".to_owned()),
                    ),
            )
            .child(caption(strings.inline_insert_note, metrics))
            .child(buttons)
            .into_any_element()
    }

    fn inline_error(
        &self,
        failure: &InlineAiFailure,
        strings: &'static TerminalLinkageStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = match failure {
            InlineAiFailure::NoProvider => strings.inline_no_provider.to_owned(),
            InlineAiFailure::VaultLocked => strings.inline_vault_locked.to_owned(),
            InlineAiFailure::Unusable => strings.inline_unusable.to_owned(),
            InlineAiFailure::Failed(reason) => {
                crate::app::copy::fill(strings.inline_failed, &[("reason", reason.as_str())])
            }
        };
        let mut buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(metrics.scale(spacing::HAIRLINE))
            .min_w_0()
            .child(
                components::compact_button(strings.inline_cancel, Variant::Ghost, metrics)
                    .id("terminal.inline_ai.cancel")
                    .debug_selector(|| "terminal.inline_ai.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_inline_ai(Some(window), cx);
                    })),
            );
        if *failure == InlineAiFailure::NoProvider {
            buttons = buttons.child(
                components::compact_button(strings.inline_setup, Variant::Primary, metrics)
                    .id("terminal.inline_ai.setup")
                    .debug_selector(|| "terminal.inline_ai.setup".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_inline_ai(Some(window), cx);
                        cx.emit(PaneRequest::OpenAiSettings);
                    })),
            );
        } else {
            buttons = buttons
                .child(
                    components::compact_button(strings.inline_open_chat, Variant::Ghost, metrics)
                        .id("terminal.inline_ai.open_chat")
                        .debug_selector(|| "terminal.inline_ai.open_chat".to_owned())
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.escalate_inline_to_chat(window, cx);
                        })),
                )
                .child(
                    components::compact_button(strings.inline_retry, Variant::Primary, metrics)
                        .id("terminal.inline_ai.retry")
                        .debug_selector(|| "terminal.inline_ai.retry".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.regenerate_inline(cx);
                        })),
                );
        }
        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .debug_selector(|| "terminal.inline_ai.error".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .whitespace_normal()
                    .min_w_0()
                    .child(SharedString::from(message)),
            )
            .child(buttons)
            .into_any_element()
    }
}

/// A muted line of small text that wraps.
fn caption(text: &str, metrics: Metrics) -> gpui::Div {
    div()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(shell_palette::TEXT_MUTED))
        .whitespace_normal()
        .min_w_0()
        .child(SharedString::from(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scan_raises_a_destructive_command_to_high_whatever_the_model_said() {
        assert_eq!(
            inline_command_risk(InlineCommandRisk::Low, "rm -rf ./build"),
            InlineCommandRisk::High
        );
        assert_eq!(
            inline_command_risk(InlineCommandRisk::Medium, "sudo apt install jq"),
            InlineCommandRisk::High
        );
        // The model's verdict stands where the scan sees nothing.
        assert_eq!(
            inline_command_risk(InlineCommandRisk::Low, "ls -S | head -5"),
            InlineCommandRisk::Low
        );
        assert_eq!(
            inline_command_risk(InlineCommandRisk::Medium, "mkdir build"),
            InlineCommandRisk::Medium
        );
        assert_eq!(
            inline_command_risk(InlineCommandRisk::High, "ls"),
            InlineCommandRisk::High
        );
    }

    #[test]
    fn the_card_stands_under_the_cursor_and_flips_over_it_near_the_bottom() {
        // Room below: under the row.
        assert_eq!(
            inline_ai_anchor(480.0, 40.0, 20.0, 100.0, 8.0),
            InlineAnchor::Below(64.0)
        );
        // The cursor on the last rows: over the row, its bottom edge just above it.
        assert_eq!(
            inline_ai_anchor(480.0, 440.0, 20.0, 100.0, 8.0),
            InlineAnchor::Above(44.0)
        );
        // A frame too short either way: as low as it fits, never above the frame.
        match inline_ai_anchor(120.0, 50.0, 20.0, 100.0, 8.0) {
            InlineAnchor::Below(top) => assert!((8.0..=74.0).contains(&top), "{top}"),
            InlineAnchor::Above(bottom) => assert!(bottom >= 8.0, "{bottom}"),
        }
    }
}
