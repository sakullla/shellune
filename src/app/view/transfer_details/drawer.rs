//! The file drawer shares its task list with the neighbouring Transfers tab.
//! A download starting or finishing must not move the directory under the pointer.
use super::*;

impl ShelluneView {
    fn reveal_drawer_transfer(
        &mut self,
        session: SessionId,
        id: TransferId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.bottom_drawer_showing(BottomDrawerTab::Files)
            || self.active != Some(session)
            || self
                .transfers
                .get(id)
                .is_none_or(|job| job.session() != session)
        {
            return;
        }
        self.open_bottom_drawer_tab(BottomDrawerTab::Transfers, cx);
        // Keep a useful filter. If the selected job would be hidden, clear
        // both the field and its index before placing the cursor by stable ID.
        let inspection = &mut self.transfer_inspection;
        if !inspection.index.rows(None).iter().any(|row| row.id == id) {
            inspection
                .search
                .update(cx, |field, cx| field.set_text("", cx));
            inspection.index.query.clear();
            inspection.index.filter = Filter::All;
            inspection.refilter(self.workspace.transfers().items());
        }
        self.transfer_scroll_tracker.pending_center_adjust = None;
        self.place_transfer_cursor(
            None,
            Cursor {
                expanded: true,
                ..Cursor::row(id)
            },
            window,
            cx,
        );
    }

    pub(in crate::app::view) fn drawer_transfer_summary(
        &self,
        session: SessionId,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let index = &self.transfer_inspection.index;
        let rows = index.rows(Some(session));
        let items = self.workspace.transfers().items();
        let mut failed = None;
        let mut failures = 0;
        let mut active = 0;
        // Rows are newest first. A waiting decision takes priority even if
        // newer jobs arrive, followed by running, queued and failed jobs.
        let mut primary = None;
        let mut best = u8::MAX;
        for row in rows.iter() {
            let task = &items[row.item];
            active += usize::from(task.is_active());
            let priority = if index.is_conflict(row) {
                0
            } else if matches!(task.state(), TransferState::Running { .. }) {
                1
            } else if task.is_active() {
                2
            } else if matches!(task.state(), TransferState::Failed { .. }) {
                failed.get_or_insert(row.id);
                failures += 1;
                3
            } else {
                4
            };
            if priority < best {
                best = priority;
                primary = Some(row);
            }
        }
        let problem = self
            .transfer_problem
            .as_ref()
            .filter(|(id, _)| *id == session)
            .map(|(_, issue)| transfer_problem_text(issue, self.strings()).to_owned());
        let skipped = self
            .transfer_skipped_folders
            .as_ref()
            .filter(|(id, _)| *id == session)
            .map(|(_, count)| {
                copy::fill(
                    self.strings().files_batch_folders_skipped,
                    &[("count", &count.to_string())],
                )
            });
        let mut bar = div()
            .id("files.transfers")
            .debug_selector(|| "files.transfers".to_owned())
            .flex()
            .flex_none()
            .flex_col()
            .min_w_0()
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CHROME))
            .track_focus(&self.files_transfer_focus)
            .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
            .on_key_down(cx.listener({
                let task = primary.map(|r| r.id);
                move |view, event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if key.key == "tab"
                        && !key.modifiers.platform
                        && !key.modifiers.control
                        && !key.modifiers.alt
                    {
                        view.files_step_stop(
                            session,
                            if key.modifiers.shift { -1 } else { 1 },
                            window,
                            cx,
                        );
                    } else if matches!(key.key.as_str(), "enter" | "space" | "right")
                        && !key.modifiers.modified()
                    {
                        if !event.is_held
                            && let Some(id) = task
                        {
                            view.reveal_drawer_transfer(session, id, window, cx);
                        }
                    } else {
                        return;
                    }
                    cx.stop_propagation();
                }
            }));
        if problem.is_some() || skipped.is_some() {
            let tone = if problem.is_some() {
                Tone::Danger
            } else {
                Tone::Warning
            };
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(tone.text())
                    .child(
                        div().flex_1().min_w_0().whitespace_normal().child(
                            [problem, skipped]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" · "),
                        ),
                    )
                    .child(self.row_icon_button(
                        "transfers.notice.dismiss".into(),
                        Icon::Close,
                        self.strings().palette_key_close,
                        false,
                        cx,
                        move |v, cx| {
                            if v.transfer_problem
                                .as_ref()
                                .is_some_and(|(id, _)| *id == session)
                            {
                                v.transfer_problem = None;
                            }
                            if v.transfer_skipped_folders
                                .as_ref()
                                .is_some_and(|(id, _)| *id == session)
                            {
                                v.transfer_skipped_folders = None;
                            }
                            cx.notify();
                        },
                    )),
            );
        }
        let Some(row) = primary else { return bar };
        let task = &items[row.item];
        let id = task.id();
        let tone = Tone::for_transfer_state(task.state());
        let conflict = index.is_conflict(row);
        let label = if conflict {
            words.resolve_conflict
        } else {
            words.view_job
        };
        let title = file_name(task.source()).unwrap_or(task.source()).to_owned();
        let status = self.transfer_status_text(task);
        let job = div()
            .id("transfers.drawer.job")
            .debug_selector(|| "transfers.drawer.job".to_owned())
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .h(metrics.hit_target())
            .px(metrics.space(spacing::HALF))
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(format!(
                "{}\n{} → {}",
                label,
                task.source(),
                task.destination()
            )))
            .child(icons::icon(
                if task.direction() == TransferDirection::Upload {
                    Icon::Upload
                } else {
                    Icon::Download
                },
                metrics.small_icon_size(),
                tone.text(),
            ))
            .when(active > 1, |el| {
                el.child(components::badge(active, tone, metrics))
            })
            .child(
                div()
                    .max_w(gpui::relative(0.35))
                    .min_w_0()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .font_weight(metrics.medium_weight())
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(tone.text())
                    .child(status),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(if conflict {
                        tone.text()
                    } else {
                        Tone::Accent.text()
                    })
                    .child(label),
            )
            .child(icons::icon(
                Icon::ChevronRight,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.reveal_drawer_transfer(session, id, window, cx)
            }));
        let summary = div()
            .flex()
            .items_center()
            .min_w_0()
            .text_size(metrics.caption_size())
            .gap(metrics.space(spacing::HALF))
            .child(job)
            .when(active == 1 && !conflict, |line| {
                line.child(self.task_controls(Some(session), row.index, task, cx))
            })
            .when_some(failed.filter(|other| *other != id), |el, failure| {
                el.child(
                    components::compact_button(
                        copy::fill(words.transfer_failures, &[("count", &failures.to_string())]),
                        Variant::Ghost,
                        metrics,
                    )
                    .id("transfers.drawer.failed")
                    .debug_selector(|| "transfers.drawer.failed".to_owned())
                    .text_color(Tone::Danger.text())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.reveal_drawer_transfer(session, failure, window, cx)
                    })),
                )
            });
        bar.child(self.session_transfer_actions(
            summary,
            session,
            active,
            failures > 0 && self.transfers.can_transfer(session),
            active == 0,
            cx,
        ))
    }
}
