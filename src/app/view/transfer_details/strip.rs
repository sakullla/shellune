use super::*;

impl ShelluneView {
    pub(in crate::app::view) fn transfer_strip(
        &self,
        id: SessionId,
        cap: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let scope = Some(id);
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux_for(self.workspace.locale());
        let zh = self.workspace.locale() == Locale::Chinese;
        let inspection = &self.transfer_inspection;
        let rows = inspection.index.rows(scope);
        let items = self.workspace.transfers().items();
        let active = self.transfers.active_count(id);
        let retry =
            self.transfers.failed_count_for_session(id) > 0 && self.transfers.can_transfer(id);
        let conflicts = rows
            .iter()
            .take_while(|row| inspection.index.is_conflict(row))
            .count();
        let collapsed = inspection.collapsed.contains(&id);
        let refusal = self
            .transfer_problem
            .as_ref()
            .filter(|(session, _)| *session == id);
        let skipped = self
            .transfer_skipped_folders
            .as_ref()
            .filter(|(session, _)| *session == id);
        let clearable =
            self.transfers.has_finished_for_session(id) || refusal.is_some() || skipped.is_some();
        let heading = div()
            .id("transfers.toggle")
            .debug_selector(|| "transfers.toggle".to_owned())
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .h(metrics.hit_target())
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(match (zh, collapsed) {
                (true, true) => "展开传输列表",
                (true, false) => "收起传输列表",
                (false, true) => "Show transfers",
                (false, false) => "Collapse transfers",
            }))
            .child(icons::icon(
                if collapsed {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                },
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(metrics.medium_weight())
                    .child(strings.transfers_heading),
            )
            // Finished work is not counted: the number is what still runs or waits.
            .when(active > 0, |heading| {
                heading.child(
                    components::badge(
                        active,
                        if conflicts > 0 {
                            Tone::Warning
                        } else {
                            Tone::Accent
                        },
                        metrics,
                    )
                    .debug_selector(|| "transfers.count".to_owned()),
                )
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                let inspection = &mut view.transfer_inspection;
                if !inspection.collapsed.remove(&id) {
                    inspection.collapsed.insert(id);
                    inspection.cursors.remove(&scope);
                }
                window.focus(&view.files_transfer_focus);
                cx.notify();
            }));
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "transfers.heading".to_owned())
            .child(heading)
            .child(div().flex_1());
        if !collapsed {
            bar = self.session_transfer_actions(bar, id, active, retry, clearable, cx);
        }
        if !rows.is_empty() {
            bar = bar.child(self.row_icon_button(
                "transfers.open_center".into(),
                Icon::Transfer,
                ux.tool_transfers_title,
                false,
                cx,
                |view, cx| view.open_tool(shell::Tool::Transfers, cx),
            ));
        }
        let mut card = div()
            .id("files.transfers")
            .debug_selector(|| "files.transfers".to_owned())
            .flex()
            .flex_col()
            .flex_shrink()
            .w_full()
            .min_h_0()
            .max_h(cap)
            .overflow_hidden()
            .track_focus(&self.files_transfer_focus)
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if view.files_transfer_key(id, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .bg(theme::swatch(palette::CHROME))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .focus(|style| style.border_color(theme::swatch(palette::FOCUS_RING)))
            .child(bar);
        if collapsed {
            return card;
        }
        let note = |text: String, tone: Tone| {
            div()
                .flex_none()
                .w_full()
                .p(metrics.space(spacing::HAIRLINE))
                .rounded(metrics.radius_small())
                .bg(tone.chip_background())
                .text_color(tone.text())
                .text_size(metrics.caption_size())
                .whitespace_normal()
                .child(SharedString::from(text))
        };
        if let Some((_, problem)) = refusal {
            card = card.child(
                note(
                    transfer_problem_text(problem, strings).to_owned(),
                    Tone::Danger,
                )
                .debug_selector(|| "transfers.refused".to_owned()),
            );
        }
        if let Some((_, folders)) = skipped {
            card = card.child(
                note(
                    copy::fill(
                        strings.files_batch_folders_skipped,
                        &[("count", &folders.to_string())],
                    ),
                    Tone::Warning,
                )
                .debug_selector(|| "transfers.skipped".to_owned()),
            );
        }
        if rows.is_empty() {
            return card;
        }
        let available = (cap - metrics.hit_target() - metrics.space(spacing::TIGHT))
            .max(self.transfer_row_height(scope));
        let panel = div()
            .flex()
            .flex_col()
            .flex_shrink()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .debug_selector(|| "transfers.panel".to_owned());
        let content = if let Some(task) = self.inspected_transfer(scope)
            && let Some(row) = rows.iter().find(|r| r.id == task)
        {
            let task = &items[row.item];
            panel
                .h(available)
                .child(self.task_row(scope, row.index, task, cx))
                .child(self.task_paths(scope, row.index, task, cx))
        } else {
            panel
                .h((self.transfer_row_height(scope) * rows.len()).min(available))
                .child(self.transfer_list(scope, cx))
        };
        card.child(
            div()
                .flex()
                .flex_col()
                .flex_shrink()
                .min_h_0()
                .debug_selector(|| "files.transfers.scroll".to_owned())
                .child(content),
        )
    }

    /// Bulk actions belong to this session, even when the global queue contains others.
    pub(super) fn session_transfer_actions(
        &self,
        mut bar: Div,
        id: SessionId,
        active: usize,
        retry: bool,
        clearable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = copy::ux_for(self.workspace.locale());
        let zh = self.workspace.locale() == Locale::Chinese;
        if active > 1 {
            bar = bar.child(
                self.text_button(
                    "transfers.cancel_all".into(),
                    ux.transfers_cancel_all,
                    Variant::Ghost,
                    cx,
                    move |v, cx| v.cancel_all_transfers(id, cx),
                )
                .tooltip(components::tooltip(if zh {
                    "取消此会话中所有未结束的传输"
                } else {
                    "Cancel all active transfers in this session"
                })),
            );
        }
        if retry {
            bar = bar.child(self.text_button(
                "transfers.retry_failed".into(),
                ux.transfers_retry_failed,
                Variant::Ghost,
                cx,
                move |v, cx| v.retry_failed_transfers(id, cx),
            ));
        }
        if clearable {
            bar = bar.child(
                self.text_button(
                    "transfers.clear_finished".into(),
                    ux.transfers_clear_finished,
                    Variant::Ghost,
                    cx,
                    move |v, cx| v.clear_finished_transfers(Some(id), cx),
                )
                .tooltip(components::tooltip(if zh {
                    "移除此会话已完成、失败和已取消的记录，保留磁盘文件"
                } else {
                    "Clear finished entries for this session. Files stay on disk."
                })),
            );
        }
        bar
    }
}
