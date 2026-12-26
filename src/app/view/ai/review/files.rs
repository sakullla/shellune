//! Batch write review. Inspecting a file and choosing to write it are separate actions.

use super::*;
use shellune_mcp::SftpWriteDiff;
use std::collections::HashMap;

const FILE_LIST_HEIGHT: f32 = 112.0;
const SESSION_WIDTH: f32 = 84.0;

#[derive(Clone)]
struct ReviewKey {
    conversation: SharedString,
    id: gpui::EntityId,
}

impl ReviewKey {
    fn current<'a>(&self, view: &'a mut ShelluneView) -> Option<&'a mut AiMultiFileApprovalBatch> {
        if self.conversation.as_ref() != view.ai_conversation_id() {
            return None;
        }
        view.ai_panel
            .streams
            .get_mut(self.conversation.as_ref())?
            .current_multi_file_approval
            .as_mut()
            .filter(|batch| batch.deny_reason.entity_id() == self.id)
    }

    fn button(&self, selector: &'static str, button: Div) -> gpui::Stateful<Div> {
        button
            .id(SharedString::from(format!("{selector}.{}", self.id)))
            .debug_selector(move || selector.to_owned())
            .flex_none()
            .tab_stop(true)
            .focusable()
            .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
    }
}

/// A delayed click cannot approve different files with the same count, an
/// unreviewed edit, a new high-risk confirmation or a replacement request.
struct Decision {
    key: ReviewKey,
    files: Vec<FileDecision>,
}

struct FileDecision {
    approved: bool,
    edited: Option<Arc<str>>,
    rechecked: bool,
}

impl FileDecision {
    fn matches(&self, file: &AiMultiFileApprovalItem, cx: &App) -> bool {
        if self.approved != file.approved {
            return false;
        }
        if !self.approved {
            return true;
        }
        let editor = file.payload_editor.read(cx);
        self.rechecked == file.recheck.is_some()
            && !editor.is_composing()
            && self
                .edited
                .as_deref()
                .unwrap_or_else(|| file.operation.full_content())
                == editor.text()
    }
}

impl Decision {
    fn shown(key: &ReviewKey, batch: &AiMultiFileApprovalBatch) -> Self {
        Self {
            key: key.clone(),
            files: batch
                .items
                .iter()
                .map(|file| FileDecision {
                    approved: file.approved,
                    edited: file.edited.clone(),
                    rechecked: file.recheck.is_some(),
                })
                .collect(),
        }
    }

    fn apply(&self, view: &mut ShelluneView, cx: &mut Context<ShelluneView>) {
        let Some(batch) = self.key.current(view) else {
            return;
        };
        if self.files.len() != batch.items.len()
            || !self
                .files
                .iter()
                .zip(&batch.items)
                .all(|(shown, file)| shown.matches(file, cx))
        {
            cx.notify();
            return;
        }
        view.ai_apply_multi_file_batch(self.key.conversation.as_ref(), cx);
    }
}

fn select(batch: &mut AiMultiFileApprovalBatch, index: usize) {
    if index < batch.items.len() && index != batch.selected_index {
        batch.selected_index = index;
        batch.editing = false;
        batch.body_scroll.set_offset(Default::default());
        batch.files_scroll.scroll_to_item(index);
    }
}

fn file_path(item: &AiMultiFileApprovalItem) -> &str {
    match &item.operation {
        ApprovalOperation::SftpWriteFile { remote_path, .. } => remote_path,
        _ => "",
    }
}

/// The first few visible characters must identify the same session on every
/// row, even when several tabs share a long name or one session has many files.
fn session_labels<'a>(
    targets: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<&'a str, String> {
    let mut labels = HashMap::new();
    for (id, name) in targets {
        labels.entry(id).or_insert_with(|| name.trim().to_owned());
    }
    if labels.len() > 1 {
        let prefix = |name: &str| name.chars().take(8).collect::<String>();
        let mut counts = HashMap::new();
        for name in labels.values() {
            *counts.entry(prefix(name)).or_insert(0) += 1;
        }
        for (id, name) in &mut labels {
            if name.is_empty() || counts[&prefix(name)] > 1 {
                *name = prefix(id);
            }
        }
    }
    labels
}

fn file_stat(item: &AiMultiFileApprovalItem, locale: copy::Locale) -> String {
    let wb = copy::workbench_ux::workbench_ux_for(locale);
    match &item.sftp_write_diff {
        SftpWriteDiff::Modified(diff) => format!("+{} −{}", diff.added, diff.removed),
        SftpWriteDiff::NewFile { lines, .. } => format!("{} +{lines}", wb.ai_diff_new_file),
        SftpWriteDiff::BinaryOrTooLarge { .. } | SftpWriteDiff::ReadFailed { .. } => {
            wb.ai_diff_no_preview.to_owned()
        }
    }
}

impl ShelluneView {
    pub(in crate::app::view::ai) fn ai_multi_file_approval_card(
        &self,
        conv_id: &str,
        batch: &AiMultiFileApprovalBatch,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = ReviewKey {
            conversation: conv_id.to_owned().into(),
            id: batch.deny_reason.entity_id(),
        };
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let common = copy::mcp_for(locale);
        let count = batch.items.len();
        let labels = session_labels(batch.items.iter().filter_map(|i| match &i.operation {
            ApprovalOperation::SftpWriteFile {
                session_id,
                session_label,
                ..
            } => Some((session_id.as_str(), session_label.as_str())),
            _ => None,
        }));
        let sessions = labels.len();
        let high = batch
            .items
            .iter()
            .any(|item| item.approved && item.risk.is_high());
        let accent = theme::swatch(if high {
            palette::DANGER
        } else {
            palette::ACCENT
        });
        let total = copy::fill(
            if sessions > 1 {
                wb.ai_diff_multi_host
            } else {
                wb.ai_diff_files_count
            },
            &[(
                "count",
                &if sessions > 1 { sessions } else { count }.to_string(),
            )],
        );
        let editing = batch.editing;
        let selected = batch.selected();
        let long = selected.is_some_and(|item| {
            !editing
                && mcp::approval_has_long_preview(
                    item.payload_editor.read(cx).text(),
                    Some(&item.sftp_write_diff),
                    false,
                )
        });
        let edit = key.clone();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .child(icons::icon(
                if high {
                    Icon::AlertTriangle
                } else {
                    Icon::File
                },
                metrics.small_icon_size(),
                accent,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "ai.diff_review.title".to_owned())
                    .child(wb.ai_diff_review_title),
            )
            .child(components::chip(
                total,
                if sessions > 1 {
                    Tone::Warning
                } else {
                    Tone::Neutral
                },
                metrics,
            ))
            .child(
                key.button(
                    "ai.diff_review.edit",
                    components::icon_only_button(
                        if editing { Icon::Check } else { Icon::Pencil },
                        metrics,
                    ),
                )
                .tooltip(components::tooltip(if editing {
                    common.approval_edit_done
                } else {
                    wb.ai_diff_edit_content
                }))
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Some(b) = edit.current(view) {
                        b.editing = !b.editing;
                        b.expanded = true;
                        b.body_scroll.set_offset(Default::default());
                        if b.editing
                            && let Some(file) = b.selected()
                        {
                            window.focus(file.payload_editor.read(cx).focus_handle());
                        } else {
                            window.focus(&b.file_focus);
                        }
                        cx.notify();
                    }
                })),
            )
            .when(long, |head| {
                let expand = key.clone();
                head.child(
                    key.button(
                        "ai.diff_review.expand",
                        components::icon_only_button(
                            if batch.expanded {
                                Icon::ChevronUp
                            } else {
                                Icon::ChevronDown
                            },
                            metrics,
                        ),
                    )
                    .tooltip(components::tooltip(if batch.expanded {
                        common.approval_collapse
                    } else {
                        common.approval_expand
                    }))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(b) = expand.current(view) {
                            b.expanded = !b.expanded;
                            b.body_scroll.set_offset(Default::default());
                            cx.notify();
                        }
                    })),
                )
            });
        let files = self.review_file_list(batch, &key, &labels, cx);
        let body = self.review_file_preview(batch, cx);
        let actions = self.review_file_actions(batch, &key, high, cx);
        div()
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .p(metrics.space(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::faded(accent, 0.45))
            .bg(theme::swatch(palette::RAISED))
            .overflow_hidden()
            .tab_group()
            .track_focus(&batch.review_focus)
            .debug_selector(|| "ai.diff_review.card".to_owned())
            .capture_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if let Some(b) = key.current(view) {
                    review_key(b, metrics, event, window, cx);
                }
            }))
            .child(header)
            .child(files)
            .child(scrollbar::bar(
                "ai.diff_review.files.scroll",
                batch.files_scroll.clone(),
            ))
            .child(body)
            .child(scrollbar::bar(
                "ai.diff_review.body.scroll",
                batch.body_scroll.clone(),
            ))
            .child(actions)
    }

    #[cfg(test)]
    pub(crate) fn displayed_file_decision_for_test(
        &self,
    ) -> impl FnOnce(&mut Self, &mut Context<Self>) + use<> {
        let id = self.ai_conversation_id();
        let batch = self
            .ai_panel
            .streams
            .get(&id)
            .unwrap()
            .current_multi_file_approval
            .as_ref()
            .unwrap();
        let key = ReviewKey {
            conversation: id.into(),
            id: batch.deny_reason.entity_id(),
        };
        let decision = Decision::shown(&key, batch);
        move |view, cx| decision.apply(view, cx)
    }

    fn review_file_list(
        &self,
        batch: &AiMultiFileApprovalBatch,
        key: &ReviewKey,
        labels: &HashMap<&str, String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let mut rows = div()
            .id(SharedString::from(format!(
                "ai.diff_review.files.{}",
                key.id
            )))
            .debug_selector(|| "ai.diff_review.files".to_owned())
            .track_scroll(&batch.files_scroll)
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .max_h(metrics.scale(FILE_LIST_HEIGHT))
            .overflow_y_scroll()
            .tooltip(components::tooltip(wb.ai_diff_keyboard))
            .when(batch.items.len() > 3, |el| {
                el.pr(metrics.space(spacing::TIGHT))
            });
        for (index, item) in batch.items.iter().enumerate() {
            let selected = batch.selected_index == index;
            let path = file_path(item);
            let name = path
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(path);
            let full = self.approval_display_target(&item.operation, item.session_tag, cx);
            let session = item
                .operation
                .session_id()
                .filter(|_| labels.len() > 1)
                .and_then(|id| labels.get(id));
            let stat = file_stat(item, locale);
            let toggle = key.clone();
            let inspect = key.clone();
            let tip = if item.approved {
                wb.ai_diff_reject_file
            } else {
                wb.ai_diff_approve_file
            };
            rows = rows.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .pr(metrics.space(spacing::HALF))
                    .bg(theme::swatch(if selected {
                        palette::ACCENT_TINT
                    } else {
                        palette::RAISED
                    }))
                    .when(!selected, |row| {
                        row.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    })
                    .child(
                        components::checkbox_target(item.approved, metrics)
                            .id(("ai.diff_review.toggle", index))
                            .debug_selector(move || format!("ai.diff_review.toggle.{index}"))
                            .tooltip(components::tooltip(format!("{tip} · {full}")))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(b) = toggle.current(view)
                                    && let Some(file) = b.items.get_mut(index)
                                {
                                    file.approved = !file.approved;
                                    window.focus(&b.file_focus);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .id(("ai.diff_review.file", index))
                            .debug_selector(move || format!("ai.diff_review.file.{index}"))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .h(metrics.hit_target())
                            .gap(metrics.space(spacing::HALF))
                            .cursor_pointer()
                            .tooltip(components::tooltip(full))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Some(b) = inspect.current(view) {
                                    select(b, index);
                                    window.focus(&b.file_focus);
                                    cx.notify();
                                }
                            }))
                            .when_some(session, |row, label| {
                                row.child(
                                    div()
                                        .debug_selector(move || {
                                            format!("ai.diff_review.session.{index}")
                                        })
                                        .flex_none()
                                        .w(metrics.scale(SESSION_WIDTH))
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(components::line_text(label.clone())),
                                )
                            })
                            .child(
                                div()
                                    .debug_selector(move || format!("ai.diff_review.name.{index}"))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .when(selected, |name| name.font_weight(FontWeight::SEMIBOLD))
                                    .text_color(theme::swatch(if selected {
                                        palette::ACCENT_ON_TINT
                                    } else {
                                        palette::TEXT_PRIMARY
                                    }))
                                    .child(components::line_text(name.to_owned())),
                            )
                            .when(item.risk.is_high(), |row| {
                                row.child(
                                    icons::icon(
                                        Icon::AlertTriangle,
                                        metrics.small_icon_size(),
                                        theme::swatch(palette::DANGER),
                                    )
                                    .flex_none(),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(SharedString::from(stat)),
                            ),
                    ),
            );
        }
        // The focus border lives outside the viewport, so an End jump can
        // reveal the complete final row without losing the border thickness.
        div()
            .flex_none()
            .min_w_0()
            .w_full()
            .track_focus(&batch.file_focus)
            .border_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
            .rounded(px(radius::SMALL))
            .overflow_hidden()
            .child(rows)
    }

    fn review_file_preview(
        &self,
        batch: &AiMultiFileApprovalBatch,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let shared = copy::mcp_for(locale);
        let mut body = div()
            .id(SharedString::from(format!(
                "ai.diff_review.body.{}",
                batch.deny_reason.entity_id()
            )))
            .debug_selector(|| "ai.diff_review.body".to_owned())
            .track_scroll(&batch.body_scroll)
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .min_w_0()
            .max_h(self.review_height(metrics.scale(FILE_LIST_HEIGHT)))
            .pr(metrics.space(spacing::TIGHT))
            .overflow_y_scroll()
            .gap(metrics.space(spacing::HALF));
        let Some(item) = batch.selected() else {
            return body;
        };
        let line = |text: String| {
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(SharedString::from(text))
        };
        if let ApprovalOperation::SftpWriteFile {
            session_id,
            session_label,
            remote_path,
            ..
        } = &item.operation
        {
            let host = self.review_session(session_id, session_label, item.session_tag, cx);
            let full = self.approval_display_target(&item.operation, item.session_tag, cx);
            body = body.child(
                line(format!("{host}\n{remote_path}"))
                    .id("ai.diff_review.target")
                    .debug_selector(|| "ai.diff_review.target".to_owned())
                    .tooltip(components::tooltip(full))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY)),
            );
        }
        if item.recheck.is_some() {
            body = body.child(
                line(wb.ai_diff_recheck.to_owned())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(|| "ai.diff_review.recheck".to_owned()),
            );
        }
        if item.risk.is_high() {
            let risk = item
                .risk
                .reasons
                .iter()
                .map(|r| mcp::mcp_risk_reason_label(shared, *r))
                .collect::<Vec<_>>()
                .join(" · ");
            body = body.child(
                line(risk)
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(|| "ai.diff_review.risk".to_owned()),
            );
        }
        if batch.editing {
            body = body.child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "ai.diff_review.editor".to_owned())
                    .child(item.payload_editor.clone()),
            );
        }
        body = body.child(mcp::render_sftp_write_diff_preview(
            "ai.diff_review",
            &item.sftp_write_diff,
            batch.expanded,
            batch.editing,
            metrics,
            locale,
        ));
        if !batch.editing && !mcp::sftp_write_diff_replaces_raw_well(&item.sftp_write_diff) {
            let text = item.payload_editor.read(cx).text();
            let visible = if batch.expanded {
                text.to_owned()
            } else {
                mcp::folded_approval_content(text)
            };
            body = body.child(
                line(visible)
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .bg(theme::swatch(palette::CANVAS))
                    .debug_selector(|| "ai.diff_review.payload".to_owned()),
            );
        }
        body
    }

    fn review_file_actions(
        &self,
        batch: &AiMultiFileApprovalBatch,
        key: &ReviewKey,
        high: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let strings = copy::ai_for(locale);
        let count = batch.approved_count();
        let mut row = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::HALF));
        for (selector, label, checked) in [
            ("ai.diff_review.approve_all", wb.ai_diff_approve_all, true),
            ("ai.diff_review.reject_all", wb.ai_diff_reject_all, false),
        ] {
            let change = key.clone();
            row = row.child(
                key.button(
                    selector,
                    components::compact_button(label, Variant::Ghost, metrics),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(b) = change.current(view) {
                        for file in &mut b.items {
                            file.approved = checked;
                        }
                        cx.notify();
                    }
                })),
            );
        }
        row = row.child(div().flex_1());
        if count > 0 {
            let deny = key.clone();
            row = row.child(
                key.button(
                    "ai.diff_review.deny_all",
                    components::compact_button(strings.approval_deny, Variant::Secondary, metrics),
                )
                .track_focus(&batch.deny_focus)
                .tooltip(components::tooltip(wb.ai_diff_reject_batch))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if deny.current(view).is_some() {
                        view.ai_deny_multi_file_batch(deny.conversation.as_ref(), cx);
                    }
                })),
            );
        }
        let requires_review = batch.items.iter().any(|i| {
            i.approved
                && i.risk.is_high()
                && i.payload_editor.read(cx).text() != i.operation.full_content()
                && i.recheck.as_deref() != Some(i.payload_editor.read(cx).text())
        });
        let (label, variant) = if count == 0 {
            (wb.ai_diff_reject_batch.to_owned(), Variant::Secondary)
        } else if requires_review {
            (
                copy::tool_policy_ux::tool_policy_for(locale)
                    .approval_review
                    .to_owned(),
                Variant::Danger,
            )
        } else {
            (
                copy::fill(wb.ai_diff_apply_selected, &[("count", &count.to_string())]),
                if high {
                    Variant::Danger
                } else {
                    Variant::Primary
                },
            )
        };
        let decision = Decision::shown(key, batch);
        row.child(
            key.button(
                "ai.diff_review.apply_selected",
                components::compact_button(label, variant, metrics),
            )
            .when(count == 0, |button| button.track_focus(&batch.deny_focus))
            .on_click(cx.listener(move |view, _, _, cx| {
                decision.apply(view, cx);
            })),
        )
    }
}

fn review_key(
    batch: &mut AiMultiFileApprovalBatch,
    metrics: Metrics,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) {
    let mods = &event.keystroke.modifiers;
    if mods.control || mods.alt || mods.platform {
        return;
    }
    let key = event.keystroke.key.as_str();
    if key == "tab" {
        cx.stop_propagation();
        if let Some(next) = window.cycle_focus_within(&batch.review_focus, mods.shift)
            && batch.editing
            && batch
                .selected()
                .is_some_and(|i| i.payload_editor.read(cx).focus_handle().is_focused(window))
        {
            reveal_settings_row(&batch.body_scroll, next);
        }
        cx.notify();
        return;
    }
    if mods.shift
        || batch
            .selected()
            .is_some_and(|i| i.payload_editor.read(cx).focus_handle().is_focused(window))
    {
        return;
    }
    if batch.file_focus.is_focused(window) {
        let current = batch.selected_index;
        let last = batch.items.len().saturating_sub(1);
        let next = match key {
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(last),
            "home" => 0,
            "end" => last,
            "space" => {
                if let Some(file) = batch.items.get_mut(current) {
                    file.approved = !file.approved;
                }
                current
            }
            _ => {
                if scrollbar::scroll_by_key(
                    metrics.control_height(),
                    &batch.body_scroll,
                    key,
                    window,
                ) {
                    cx.stop_propagation();
                }
                return;
            }
        };
        select(batch, next);
        cx.stop_propagation();
        cx.notify();
    } else if scrollbar::scroll_by_key(metrics.control_height(), &batch.body_scroll, key, window) {
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::session_labels;

    #[test]
    fn session_columns_distinguish_ambiguous_titles_and_repeated_hosts() {
        let labels = session_labels(
            [
                ("12345678-1", "prod"),
                ("12345678-1", "prod"),
                ("456789ab-2", "web-cluster-1"),
                ("789abcde-3", "web-cluster-2"),
                ("abcdef01-4", "  "),
            ]
            .into_iter(),
        );
        assert_eq!(labels.len(), 4);
        assert_eq!(labels["12345678-1"], "prod");
        assert_eq!(labels["456789ab-2"], "456789ab");
        assert_eq!(labels["789abcde-3"], "789abcde");
        assert_eq!(labels["abcdef01-4"], "abcdef01");
    }
}
