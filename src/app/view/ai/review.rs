//! Inline review for actions requested by the chat assistant.
use super::super::mcp;
use super::*;
use crate::app::scrollbar;

mod files;

impl ShelluneView {
    pub(super) fn ai_prepare_split_review(&mut self, conversation: &str) {
        use crate::app::workbench::{DockTool, RightDockLayout};
        if self.right_dock_layout() == RightDockLayout::Stacked
            && self.ai_side_panel_drawn()
            && conversation == self.ai_conversation_id()
        {
            self.right_dock.focus(DockTool::Ai);
            self.sync_session_side_panel_from_dock();
        }
    }

    /// Sticky approval card pinned directly above the composer when Troubleshooting
    /// Assistant pauses before executing a write/exec/SFTP/connect tool (R3, R8, R11).
    ///
    /// Uses a 3-part layout: fixed header + bounded scrollable payload body + fixed
    /// bottom action bar so Approve/Deny buttons can never be scrolled or pushed out of view.
    pub(super) fn ai_approval_card(
        &self,
        conv_id: &str,
        pending: &AiPendingToolApproval,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let shared = copy::mcp_for(locale);
        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let id = pending.deny_reason.entity_id();
        let high = pending.risk.is_high();
        let capability = Capability::for_tool(pending.operation.tool_name());
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let action_owned;
        let action: &str = match &pending.operation {
            AiPendingOperation::Read { .. } => words.capability_read_terminal,
            AiPendingOperation::Write(op) => mcp::mcp_operation_label(shared, op),
            AiPendingOperation::ExternalMcp {
                server_name,
                raw_tool_name,
                ..
            } => {
                action_owned = format!(
                    "{} · {raw_tool_name}",
                    copy::fill(wb.ext_mcp_source_server, &[("server", server_name)])
                );
                &action_owned
            }
        };
        let full_target = self.ai_review_target(pending, cx);
        let short = self.compact_review_target(pending, &full_target, cx);
        let target = copy::fill(strings.approval_target, &[("target", &short)]);
        let payload = match &pending.operation {
            AiPendingOperation::Read { .. }
            | AiPendingOperation::Write(ApprovalOperation::ConnectHost { .. }) => None,
            AiPendingOperation::Write(operation) => Some(match &pending.payload_editor {
                Some(editor) => editor.read(cx).text().to_owned(),
                None => ai_operation_payload_preview(operation),
            }),
            AiPendingOperation::ExternalMcp { redacted_args, .. } => Some(redacted_args.clone()),
        };
        let risk_text = if high {
            pending
                .risk
                .reasons
                .iter()
                .map(|reason| mcp::mcp_risk_reason_label(shared, *reason))
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            words.approval_standard.to_owned()
        };
        let caption = |text: String| {
            div()
                .w_full()
                .min_w_0()
                .flex_none()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(SharedString::from(text))
        };
        let button = |key: &'static str, button: Div| {
            button
                .id(SharedString::from(format!("{key}.{id}")))
                .debug_selector(move || key.to_owned())
                .tab_stop(true)
                .focusable()
                .focus(|s| s.border_color(theme::swatch(palette::ACCENT)))
        };
        let accent = if high {
            palette::DANGER
        } else {
            palette::ACCENT
        };
        let mut header = div()
            .flex()
            .items_center()
            .flex_none()
            .min_w_0()
            .w_full()
            .gap(metrics.scale(spacing::TIGHT))
            .child(icons::icon(
                if high {
                    Icon::AlertTriangle
                } else {
                    Icon::Sparkle
                },
                metrics.small_icon_size(),
                theme::swatch(accent),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "ai.approval.title".to_owned())
                    .child(SharedString::from(format!(
                        "{} · {action}",
                        words.source_ai
                    ))),
            );
        if high {
            header = header.child(
                components::chip(shared.approval_high_risk, Tone::Danger, metrics)
                    .id("ai.approval.high_risk")
                    .tooltip(components::tooltip(strings.approval_high_risk))
                    .debug_selector(|| "ai.approval.high_risk".to_owned()),
            );
        }
        if let Some(editor) = &pending.payload_editor {
            let editor = editor.clone();
            let conv = conv_id.to_owned();
            let icon = if pending.editing {
                Icon::Check
            } else {
                Icon::Pencil
            };
            header = header.child(
                button(
                    "ai.approval.edit",
                    components::icon_only_button(icon, metrics),
                )
                .tooltip(components::tooltip(if pending.editing {
                    shared.approval_edit_done
                } else {
                    strings.approval_edit_label
                }))
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Some(card) = view.ai_pending_card_mut(&conv, id) {
                        card.editing = !card.editing;
                        card.body_scroll.set_offset(Default::default());
                        card.expanded = true;
                        card.options_open = false;
                        if card.editing {
                            window.focus(editor.read(cx).focus_handle());
                        }
                        cx.notify();
                    }
                })),
            );
        }
        let long = mcp::approval_has_long_preview(
            payload.as_deref().unwrap_or(""),
            pending.sftp_write_diff.as_ref(),
            pending.editing,
        );
        if long && !pending.editing {
            let conv = conv_id.to_owned();
            let (icon, label) = if pending.expanded {
                (Icon::ChevronUp, shared.approval_collapse)
            } else {
                (Icon::ChevronDown, shared.approval_expand)
            };
            header = header.child(
                button(
                    "ai.approval.expand",
                    components::icon_only_button(icon, metrics),
                )
                .tooltip(components::tooltip(label))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(card) = view.ai_pending_card_mut(&conv, id) {
                        card.expanded = !card.expanded;
                        card.body_scroll.set_offset(Default::default());
                        cx.notify();
                    }
                })),
            );
        }
        if let Some(text) = payload.clone() {
            let key = format!("ai.approval.copy.{id}");
            let (icon, hint) = if self.is_copied_feedback(&key) {
                (Icon::Check, shared.toast_approval_content_copied)
            } else {
                (Icon::Copy, shared.approval_copy)
            };
            header = header.child(
                button(
                    "ai.approval.copy",
                    components::icon_only_button(icon, metrics),
                )
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.copy_approval_content(&key, text.clone(), cx);
                })),
            );
        }
        let mut body = div()
            .id(SharedString::from(format!("ai.approval.body.{id}")))
            .track_focus(&pending.body_focus)
            .track_scroll(&pending.body_scroll)
            .debug_selector(|| "ai.approval.body".to_owned())
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .max_h(self.review_height(px(0.)))
            .pr(metrics.space(spacing::TIGHT))
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HALF));
        body = body.child(
            caption(target)
                .id("ai.approval.target")
                .tooltip(components::tooltip(full_target))
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .debug_selector(|| "ai.approval.target".to_owned()),
        );
        if let AiPendingOperation::Write(op) = &pending.operation
            && let Some(detail) = mcp::approval_scope_detail(op, words, shared)
        {
            body = body.child(caption(detail).debug_selector(|| "ai.approval.scope".to_owned()));
        }
        if pending.options_open {
            let conv = conv_id.to_owned();
            body =
                body.child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            button(
                                "ai.approval.reason",
                                components::compact_button(
                                    words.approval_reason,
                                    Variant::Ghost,
                                    metrics,
                                ),
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    if let Some(card) = view.ai_pending_card_mut(&conv, id) {
                                        card.reason_open = true;
                                        card.body_scroll.set_offset(Default::default());
                                        card.options_open = false;
                                        window.focus(card.deny_reason.read(cx).focus_handle());
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(
                            button(
                                "ai.approval.manage",
                                components::compact_button(
                                    words.approval_manage,
                                    Variant::Ghost,
                                    metrics,
                                ),
                            )
                            .on_click(cx.listener(
                                |view, _, window, cx| view.open_tool_permissions(window, cx),
                            )),
                        ),
                );
            if !high && let Some(capability) = capability {
                let conv = conv_id.to_owned();
                let permanent = conv_id.to_owned();
                let chat = copy::fill(words.approval_grant_chat, &[("tool", action)]);
                let all = copy::fill(
                    words.approval_grant_all,
                    &[(
                        "capability",
                        super::super::tool_policy::capability_label(words, capability),
                    )],
                );
                body = body
                    .child(caption(chat))
                    .child(
                        button(
                            "ai.approval.allow_session",
                            components::compact_button(
                                words.approval_chat,
                                Variant::Secondary,
                                metrics,
                            ),
                        )
                        .flex_none()
                        .tooltip(components::tooltip(strings.approval_allow_session))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.ai_approve_pending_tool(&conv, id, ApprovalScope::Chat, cx)
                        })),
                    )
                    .child(caption(all))
                    .child(
                        button(
                            "ai.approval.always_allow",
                            components::compact_button(
                                words.approval_always_allow,
                                Variant::Secondary,
                                metrics,
                            ),
                        )
                        .flex_none()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.ai_approve_pending_tool(&permanent, id, ApprovalScope::Always, cx)
                        })),
                    );
            }
        }
        if pending.reason_open {
            body = body.child(
                div()
                    .flex_none()
                    .min_w_0()
                    .w_full()
                    .debug_selector(|| "ai.approval.deny_reason".to_owned())
                    .child(pending.deny_reason.clone()),
            );
        }
        if pending.recheck.is_some() {
            body = body.child(
                caption(words.approval_changed.to_owned())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(|| "ai.approval.recheck".to_owned()),
            );
        }
        if pending.context.is_alternate_screen {
            body = body.child(
                caption(strings.approval_tui_warning.to_owned())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(|| "ai.approval.tui_warning".to_owned()),
            );
        }
        body = body.child(
            caption(risk_text)
                .when(high, |line| line.text_color(theme::swatch(palette::DANGER)))
                .debug_selector(|| "ai.approval.risk".to_owned()),
        );
        let diff_replaces_raw = !pending.editing
            && pending
                .sftp_write_diff
                .as_ref()
                .is_some_and(mcp::sftp_write_diff_replaces_raw_well);
        if pending.editing
            && let Some(editor) = &pending.payload_editor
        {
            body = body.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .debug_selector(|| "ai.approval.payload_editor".to_owned())
                    .child(editor.clone()),
            );
            if let Some(diff) = pending.sftp_write_diff.as_ref() {
                body = body.child(mcp::render_sftp_write_diff_preview(
                    "ai.approval",
                    diff,
                    pending.expanded,
                    true,
                    metrics,
                    locale,
                ));
            }
        } else {
            if let Some(diff) = pending.sftp_write_diff.as_ref() {
                body = body.child(mcp::render_sftp_write_diff_preview(
                    "ai.approval",
                    diff,
                    pending.expanded,
                    false,
                    metrics,
                    locale,
                ));
            }
            if !diff_replaces_raw {
                if let Some(text) = payload {
                    let visible = if long && !pending.expanded {
                        mcp::folded_approval_content(&text)
                    } else {
                        text
                    };
                    body = body.child(
                        caption(visible)
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .bg(theme::swatch(palette::CANVAS))
                            .p(metrics.scale(spacing::HALF))
                            .rounded(px(radius::SMALL))
                            .debug_selector(|| "ai.approval.payload".to_owned()),
                    );
                } else {
                    body = body.child(
                        caption(words.approval_read_note.to_owned())
                            .debug_selector(|| "ai.approval.read_note".to_owned()),
                    );
                }
            }
        }
        let conv_keys = conv_id.to_owned();
        let conv_options = conv_id.to_owned();
        let conv_deny = conv_id.to_owned();
        let conv_approve = conv_id.to_owned();
        let label = match &pending.operation {
            AiPendingOperation::Read { .. } => words.approval_read_once,
            AiPendingOperation::Write(op)
                if high
                    && pending.recheck.is_none()
                    && pending
                        .payload_editor
                        .as_ref()
                        .is_some_and(|editor| editor.read(cx).text() != op.full_content()) =>
            {
                words.approval_review
            }
            AiPendingOperation::Write(ApprovalOperation::ExecuteTerminalCommand { .. }) => {
                words.approval_execute_once
            }
            _ => words.approval_allow_once,
        };
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                button(
                    "ai.approval.grants",
                    components::icon_only_button(
                        if pending.options_open {
                            Icon::ChevronUp
                        } else {
                            Icon::More
                        },
                        metrics,
                    ),
                )
                .tooltip(components::tooltip(words.approval_more))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(card) = view.ai_pending_card_mut(&conv_options, id) {
                        card.options_open = !card.options_open;
                        card.body_scroll.set_offset(Default::default());
                        cx.notify();
                    }
                })),
            )
            .child(div().flex_1())
            .child(
                button(
                    "ai.approval.deny",
                    components::compact_button(strings.approval_deny, Variant::Secondary, metrics),
                )
                .track_focus(&pending.deny_focus)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.ai_reject_pending_tool(&conv_deny, id, None, cx)
                })),
            )
            .child(
                button(
                    "ai.approval.approve",
                    components::compact_button(
                        label,
                        if high {
                            Variant::Danger
                        } else {
                            Variant::Primary
                        },
                        metrics,
                    ),
                )
                .tooltip(components::tooltip(strings.approval_approve))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.ai_approve_pending_tool(&conv_approve, id, ApprovalScope::Once, cx)
                })),
            );
        div()
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::faded(theme::swatch(accent), 0.45))
            .bg(theme::swatch(palette::RAISED))
            .overflow_hidden()
            .tab_group()
            .track_focus(&pending.review_focus)
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let m = &event.keystroke.modifiers;
                if m.control || m.alt || m.platform {
                    return;
                }
                let Some(pending) = this.ai_pending_card_mut(&conv_keys, id) else {
                    return;
                };
                let scroll = &pending.body_scroll;
                if event.keystroke.key == "tab" {
                    cx.stop_propagation();
                    if let Some(next) = window.cycle_focus_within(&pending.review_focus, m.shift)
                        && pending.body_focus.contains_focused(window, cx)
                    {
                        reveal_settings_row(scroll, next);
                    }
                    cx.notify();
                    return;
                }
                if !m.shift
                    && !pending
                        .deny_reason
                        .read(cx)
                        .focus_handle()
                        .is_focused(window)
                    && !pending
                        .payload_editor
                        .as_ref()
                        .is_some_and(|area| area.read(cx).focus_handle().is_focused(window))
                    && scrollbar::scroll_by_key(
                        metrics.control_height(),
                        scroll,
                        &event.keystroke.key,
                        window,
                    )
                {
                    cx.stop_propagation();
                }
            }))
            .debug_selector(|| "ai.approval.card".to_owned())
            .child(header)
            .child(body)
            .child(scrollbar::bar(
                "ai.approval.scroll",
                pending.body_scroll.clone(),
            ))
            .child(actions)
    }

    pub(super) fn ai_review_target(
        &self,
        pending: &AiPendingToolApproval,
        cx: &gpui::App,
    ) -> String {
        match &pending.operation {
            AiPendingOperation::Write(op) => {
                self.approval_display_target(op, pending.session_tag, cx)
            }
            AiPendingOperation::Read {
                session_label,
                session_id,
                ..
            } => {
                let endpoint = self.approval_endpoint(pending.session_tag, cx);
                let label = endpoint.as_deref().unwrap_or(session_label);
                format!("{label} · {session_id}")
            }
            AiPendingOperation::ExternalMcp {
                server_name,
                transport_label,
                raw_tool_name,
                ..
            } => format!("{server_name} ({transport_label}) · {raw_tool_name}"),
        }
    }
}

/// The input and review actions stay outside the preview, including when the
/// selected file contains a long diff or a single unbroken command.
const PREVIEW_HEIGHT: f32 = 284.0;
const MIN_PREVIEW_HEIGHT: f32 = 64.0;
const PREVIEW_RESERVE: f32 = 402.0;

impl ShelluneView {
    fn review_height(&self, extra: gpui::Pixels) -> gpui::Pixels {
        let metrics = self.metrics();
        (self.viewport_height - metrics.scale(PREVIEW_RESERVE) - extra).clamp(
            metrics.scale(MIN_PREVIEW_HEIGHT),
            metrics.scale(PREVIEW_HEIGHT),
        )
    }

    fn review_session(
        &self,
        session: &str,
        label: &str,
        tag: Option<shellune_core::EventTag>,
        cx: &App,
    ) -> String {
        let endpoint = self.approval_endpoint(tag, cx);
        let name = label.trim();
        let identity = match endpoint {
            Some(endpoint) if !name.is_empty() && endpoint != name => {
                format!("{endpoint} · {name}")
            }
            Some(endpoint) => endpoint,
            None if name.is_empty() => return session.to_owned(),
            None => name.to_owned(),
        };
        let short: String = session.chars().take(8).collect();
        format!("{identity} · {short}")
    }

    /// Long internal identifiers are available on hover. The account, endpoint
    /// and full remote path remain directly readable in the decision.
    fn compact_review_target(
        &self,
        pending: &AiPendingToolApproval,
        full: &str,
        cx: &App,
    ) -> String {
        let tag = pending.session_tag;
        match &pending.operation {
            AiPendingOperation::Read {
                session_id,
                session_label,
                ..
            }
            | AiPendingOperation::Write(
                ApprovalOperation::InsertTerminalText {
                    session_id,
                    session_label,
                    ..
                }
                | ApprovalOperation::ExecuteTerminalCommand {
                    session_id,
                    session_label,
                    ..
                },
            ) => self.review_session(session_id, session_label, tag, cx),
            AiPendingOperation::Write(ApprovalOperation::SftpWriteFile {
                session_id,
                session_label,
                remote_path,
                ..
            }) => {
                let host = self.review_session(session_id, session_label, tag, cx);
                format!("{host}\n{remote_path}")
            }
            _ => full.to_owned(),
        }
    }
}
