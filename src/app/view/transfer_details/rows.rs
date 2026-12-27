use super::*;
use crate::app::components::ControlState;

const STRIP_ROW_HEIGHT: f32 = 80.0;
/// The progress bar of a row of the drawer, before zoom.
const PROGRESS_WIDTH: f32 = 96.0;
/// A list narrower than this keeps the name and the state of a task and leaves the rest
/// to its details, before zoom.
const ROOMY_LIST_WIDTH: f32 = 700.0;

impl ShelluneView {
    pub(super) fn transfer_row_height(&self, scope: Scope) -> gpui::Pixels {
        if scope.is_some() {
            self.metrics().scale(STRIP_ROW_HEIGHT)
        } else {
            drawer_row_height(self.metrics())
        }
    }

    /// Whether the list of the drawer has room for more than names and states.
    fn transfer_list_roomy(&self) -> bool {
        let share = if self.inspected_transfer(None).is_some() {
            1.0 - DETAILS_SHARE
        } else {
            1.0
        };
        (self.viewport_width - self.workbench_left_inline_width()) * share
            >= self.metrics().scale(ROOMY_LIST_WIDTH)
    }

    pub(super) fn transfer_list(&self, scope: Scope, cx: &mut Context<Self>) -> Div {
        let inspection = &self.transfer_inspection;
        let rows = inspection.index.rows(scope);
        let list = inspection.list(scope).clone();
        let prefix = prefix(scope);
        let weak = cx.entity().downgrade();
        let visible = gpui::uniform_list(
            SharedString::from(format!("{prefix}.items")),
            rows.len(),
            move |range, _, app| {
                weak.update(app, |view, cx| {
                    if !Rc::ptr_eq(&rows, &view.transfer_inspection.index.rows(scope)) {
                        return Vec::new();
                    }
                    let items = view.workspace.transfers().items();
                    range
                        .filter_map(|i| {
                            let row = rows.get(i)?;
                            let task = items.get(row.item).filter(|t| t.id() == row.id)?;
                            Some(view.task_row(scope, row.index, task, cx))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            },
        )
        .track_scroll(list.clone())
        .size_full();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .debug_selector(move || format!("{prefix}.list"))
            .child(visible)
            .child(crate::app::scrollbar::for_list(
                SharedString::from(format!("{prefix}.scrollbar")),
                &list,
            ))
    }

    pub(super) fn task_controls(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Div {
        self.task_buttons(scope, index, task, self.task_actions(task, false), cx)
    }

    fn task_buttons(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        actions: Vec<Action>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let id = task.id();
        let cursor = self.transfer_inspection.cursor(scope, id);
        let locale = self.workspace.locale();
        let mut controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        for action in actions {
            let key = action.key(task);
            let label = action.label(task, self.strings(), locale);
            let hint = match action {
                Action::KeepAll | Action::ReplaceAll => Some(if locale == Locale::Chinese {
                    "应用于本次会话当前批次的所有同名文件"
                } else {
                    "Apply to all conflicts in this session’s current batch"
                }),
                Action::Keep => Some(if locale == Locale::Chinese {
                    "保留目标文件，跳过本次传输"
                } else {
                    "Keep the existing file and skip this transfer"
                }),
                Action::Remove | Action::Reveal => Some(label),
                _ => None,
            };
            let button = match action {
                Action::Remove => components::icon_only_button(Icon::Close, metrics),
                Action::Reveal => components::icon_only_button(Icon::FolderOpen, metrics),
                _ => {
                    let variant = match action {
                        Action::Replace | Action::ReplaceAll => Variant::Danger,
                        Action::Cancel | Action::KeepAll => Variant::Ghost,
                        Action::Restart if task.resume_hint().is_some() => Variant::Ghost,
                        _ => Variant::Secondary,
                    };
                    components::compact_button(label, variant, metrics)
                }
            };
            controls = controls.child(
                button
                    .id(SharedString::from(format!("{prefix}.{key}.{id}")))
                    .debug_selector(move || format!("{prefix}.{key}.{index}"))
                    .when_some(hint, |b, hint| b.tooltip(components::tooltip(hint)))
                    .when(cursor.is_some_and(|c| c.action == Some(action)), |b| {
                        b.border_1()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(view.transfer_list_focus(scope));
                        view.run_transfer_action(scope, id, action, cx);
                    })),
            );
        }
        controls
    }

    /// What a row says about its task, the whole of it for the tooltip, and whether the
    /// connection a retry needs is gone.
    fn task_status(&self, task: &Transfer) -> (String, String, bool) {
        let pending = self.transfers.pending_decision(task);
        let conflict = task.state().is_awaiting_overwrite() && pending.is_none();
        let offline = actions::recoverable(task)
            && !task.protocol().is_inband()
            && !self.transfers.can_retry(task);
        let status = if let Some(choice) = pending {
            let action = match choice {
                shellune_core::OverwriteChoice::KeepExisting => Action::Keep,
                shellune_core::OverwriteChoice::Replace => Action::Replace,
                shellune_core::OverwriteChoice::Rename => Action::Rename,
            };
            let locale = self.workspace.locale();
            let note = if locale == Locale::Chinese {
                "等待确认"
            } else {
                "Awaiting confirmation"
            };
            format!("{} · {note}", action.label(task, self.strings(), locale))
        } else if conflict {
            format!(
                "{} · {}",
                self.strings().transfers_overwrite_question,
                task.destination()
            )
        } else {
            self.transfer_status_text(task)
        };
        let description = if conflict || pending.is_some() {
            status.clone()
        } else if offline {
            format!(
                "{}\n{}",
                self.transfer_detail(task),
                self.strings().transfers_problem_no_connection
            )
        } else {
            self.transfer_detail(task)
        };
        (status, description, offline)
    }

    /// One line of the drawer's queue: what, where and how far, then what can be done.
    /// What a task needs from the user stays in view; removing its record and showing
    /// its file wait for the pointer or the cursor, and are in the row's menu.
    fn center_task_row(
        &self,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let prefix = prefix(None);
        let id = task.id();
        let tone = Tone::for_transfer_state(task.state());
        let cursor = self.transfer_inspection.cursor(None, id);
        let roomy = self.transfer_list_roomy();
        let conflict =
            task.state().is_awaiting_overwrite() && self.transfers.pending_decision(task).is_none();
        let (status, description, offline) = self.task_status(task);
        let host = self.transfer_host_label(task);
        let title = file_name(task.source()).unwrap_or(task.source()).to_owned();
        let arrow = if task.direction() == TransferDirection::Upload {
            Icon::Upload
        } else {
            Icon::Download
        };
        let share = matches!(
            task.state(),
            TransferState::Running { .. } | TransferState::Paused { .. }
        )
        .then(|| task.state().permille())
        .flatten();
        let status = match share {
            Some(permille) if !roomy => format!("{}%", permille / 10),
            // The file is named beside it; its whole path is in the tooltip and details.
            _ if conflict => self.strings().transfers_overwrite_question.to_owned(),
            _ => status,
        };
        // The protocol matters only where it is not the usual one.
        let meta = if task.protocol() == shellune_core::TransferProtocol::Sftp {
            host.clone()
        } else {
            format!("{host} · {}", task.protocol().label())
        };
        let name = div()
            .id(SharedString::from(format!("{prefix}.details.{id}")))
            .debug_selector(move || format!("{prefix}.details.{index}"))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .tooltip(components::tooltip(format!(
                "{} · {host} · {}\n{} → {}",
                self.direction_label(task.direction()),
                task.protocol().label(),
                task.source(),
                task.destination()
            )))
            .child(icons::icon(arrow, metrics.small_icon_size(), tone.text()).flex_none())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(move || format!("{prefix}.name.{index}"))
                    .child(components::line_text(title)),
            )
            .when(roomy, |name| {
                name.child(
                    div()
                        .min_w_0()
                        .max_w(gpui::relative(0.4))
                        .flex_shrink()
                        .truncate()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || format!("{prefix}.protocol.{index}"))
                        .child(components::line_text(meta)),
                )
            });
        let state = div()
            .id(SharedString::from(format!("{prefix}.line.{id}")))
            .flex()
            .items_center()
            .min_w_0()
            .max_w(gpui::relative(0.46))
            .gap(metrics.space(spacing::TIGHT))
            .tooltip(components::tooltip(description))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tone.text())
                    .debug_selector(move || format!("{prefix}.state.{index}"))
                    .child(components::line_text(status)),
            )
            .when(offline && roomy, |state| {
                state.child(
                    div()
                        .flex_none()
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(move || format!("{prefix}.offline.{index}"))
                        .child(if self.workspace.locale() == Locale::Chinese {
                            "连接不可用"
                        } else {
                            "Offline"
                        }),
                )
            });
        let (quiet, kept): (Vec<_>, Vec<_>) = self
            .task_actions(task, false)
            .into_iter()
            .filter(|action| roomy || !action.whole_batch())
            .partition(|action| matches!(action, Action::Remove | Action::Reveal));
        let selected = cursor.is_some();
        let state_of_row = if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        components::compact_row_frame(state_of_row, false, metrics)
            .id(SharedString::from(format!("{prefix}.task.{id}")))
            .debug_selector(move || format!("{prefix}.row.{index}"))
            .h(self.transfer_row_height(None))
            .overflow_hidden()
            .text_size(metrics.caption_size())
            .cursor_pointer()
            .when(conflict && !selected, |row| {
                row.bg(Tone::Warning.chip_background())
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                view.toggle_transfer_detail(None, id, window, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_transfer_menu(id, event.position, window, cx);
                }),
            )
            .child(name)
            .children(share.map(|permille| {
                div()
                    .flex_none()
                    .w(metrics.scale(if roomy {
                        PROGRESS_WIDTH
                    } else {
                        PROGRESS_WIDTH / 2.0
                    }))
                    .debug_selector(move || format!("{prefix}.progress.{index}"))
                    .child(components::progress_bar(
                        SharedString::from(format!("{prefix}.progress.bar.{id}")),
                        components::Progress::Determinate(f32::from(permille) / 1000.0),
                        metrics,
                    ))
            }))
            .child(state)
            .when(!kept.is_empty(), |row| {
                let kept = self.task_buttons(None, index, task, kept, cx);
                row.child(kept.when(conflict, |kept| {
                    kept.debug_selector(move || format!("{prefix}.overwrite.{index}"))
                }))
            })
            .when(!quiet.is_empty(), |row| {
                row.child(components::RevealedActions::new(
                    format!("{prefix}.actions.{id}"),
                    components::ROW_GROUP,
                    components::Attention {
                        selected,
                        ..components::Attention::default()
                    },
                    self.task_buttons(None, index, task, quiet, cx),
                ))
            })
    }

    pub(super) fn task_row(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if scope.is_none() {
            return self.center_task_row(index, task, cx);
        }
        let prefix = prefix(scope);
        let metrics = self.metrics();
        let id = task.id();
        let tone = Tone::for_transfer_state(task.state());
        let selected = self.transfer_inspection.cursor(scope, id);
        let expanded = selected.is_some_and(|c| c.expanded);
        let pending = self.transfers.pending_decision(task);
        let conflict = task.state().is_awaiting_overwrite() && pending.is_none();
        let host = self.transfer_host_label(task);
        let title = file_name(task.source()).unwrap_or(task.source()).to_owned();
        let arrow = if task.direction() == TransferDirection::Upload {
            Icon::Upload
        } else {
            Icon::Download
        };
        let route = match task.direction() {
            TransferDirection::Upload => {
                format!("{} → {host}:{}", task.source(), task.destination())
            }
            TransferDirection::Download => {
                format!("{host}:{} → {}", task.source(), task.destination())
            }
        };
        let meta = task.protocol().label();
        let details = div()
            .id(SharedString::from(format!("{prefix}.details.{id}")))
            .debug_selector(move || format!("{prefix}.details.{index}"))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::NARROW))
            .cursor_pointer()
            .tooltip(components::tooltip(format!(
                "{}\n{route}",
                self.strings().transfer_details
            )))
            .child(icons::icon(
                if expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(icons::icon(arrow, metrics.small_icon_size(), tone.text()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .text_size(metrics.label_size())
                    .debug_selector(move || format!("{prefix}.name.{index}"))
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.summary.{index}"))
                    .child(
                        div()
                            .debug_selector(move || format!("{prefix}.protocol.{index}"))
                            .truncate()
                            .child(SharedString::from(meta)),
                    ),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.toggle_transfer_detail(scope, id, window, cx);
            }));
        let controls = self.task_controls(scope, index, task, cx);
        let mut head = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(details);
        let mut tail = None;
        if conflict {
            tail = Some(controls);
        } else {
            head = head.child(controls);
        }
        let (status, description, offline) = self.task_status(task);
        let mut line = div()
            .id(SharedString::from(format!("{prefix}.line.{id}")))
            .flex()
            .items_center()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .tooltip(components::tooltip(description))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tone.text())
                    .debug_selector(move || format!("{prefix}.state.{index}"))
                    .child(SharedString::from(status)),
            );
        if offline && !expanded {
            let offline_label = if self.workspace.locale() == Locale::Chinese {
                "连接不可用"
            } else {
                "Offline"
            };
            line = line.child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || format!("{prefix}.offline.{index}"))
                    .child(offline_label),
            );
        }
        let progress = if matches!(
            task.state(),
            TransferState::Running { .. } | TransferState::Paused { .. }
        ) {
            task.state().permille().map(|permille| {
                div()
                    .flex()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || format!("{prefix}.progress.{index}"))
                    .child(components::progress_bar(
                        SharedString::from(format!("{prefix}.progress.bar.{id}")),
                        components::Progress::Determinate(f32::from(permille) / 1000.0),
                        metrics,
                    ))
            })
        } else {
            None
        };
        div()
            .id(SharedString::from(format!("{prefix}.task.{id}")))
            .debug_selector(move || format!("{prefix}.row.{index}"))
            .flex()
            .flex_col()
            .flex_none()
            .justify_center()
            .min_w_0()
            .w_full()
            .h(self.transfer_row_height(scope))
            .overflow_hidden()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_medium())
            .text_size(metrics.caption_size())
            .border_1()
            .border_color(theme::clear())
            .when(conflict, |row| row.bg(Tone::Warning.chip_background()))
            .when(expanded, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
            .when(selected.is_some_and(|c| c.action.is_none()), |row| {
                row.border_color(theme::swatch(palette::ACCENT))
            })
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.toggle_transfer_detail(scope, id, window, cx);
            }))
            .child(head.when(conflict, |head| {
                head.debug_selector(move || format!("{prefix}.overwrite.{index}"))
            }))
            .child(line)
            .children(progress)
            .children(tail)
    }

    /// The whole state of the task over its paths, which a row can only shorten, and the
    /// answers for the whole batch where the row had no room for them.
    fn task_details_status(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if scope.is_some() {
            return None;
        }
        let metrics = self.metrics();
        let (status, ..) = self.task_status(task);
        let batch: Vec<_> = self
            .task_actions(task, false)
            .into_iter()
            .filter(|action| action.whole_batch() && !self.transfer_list_roomy())
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .min_w_0()
                .gap(metrics.space(spacing::HAIRLINE))
                .px(metrics.space(spacing::TIGHT + spacing::HAIRLINE))
                .pb(metrics.space(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .child(
                    div()
                        .whitespace_normal()
                        .text_color(Tone::for_transfer_state(task.state()).text())
                        .child(components::line_text(status)),
                )
                .when(!batch.is_empty(), |details| {
                    details.child(self.task_buttons(scope, index, task, batch, cx).flex_wrap())
                }),
        )
    }

    pub(super) fn task_paths(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let id = task.id();
        let words = self.strings();
        let locale = self.workspace.locale();
        let scroll = self.transfer_inspection.detail_scroll(scope);
        let mut paths = div()
            .id(SharedString::from(format!("{prefix}.paths.{id}")))
            .debug_selector(move || format!("{prefix}.paths.{index}"))
            .track_scroll(scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY));
        for action in [Action::Source, Action::Target, Action::Partial] {
            let Some(value) = action.path(task) else {
                continue;
            };
            let key = action.key(task);
            let label = action.label(task, words, locale);
            let marked = self
                .transfer_inspection
                .cursor(scope, id)
                .is_some_and(|c| c.action == Some(action));
            paths = paths.child(
                div()
                    .id(SharedString::from(format!("{prefix}.{key}.{id}")))
                    .debug_selector(move || format!("{prefix}.{key}.{index}"))
                    .flex()
                    .flex_none()
                    .items_start()
                    .min_w_0()
                    .w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .p(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_small())
                    .border_1()
                    .border_color(if marked {
                        theme::swatch(palette::FOCUS_RING)
                    } else {
                        theme::clear()
                    })
                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .cursor_pointer()
                    .tooltip(components::tooltip(copy::ux().files_copy_path))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(
                                div()
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .whitespace_normal()
                                    .child(SharedString::from(value.to_owned())),
                            ),
                    )
                    .child(icons::icon(
                        Icon::Copy,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    ))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(view.transfer_list_focus(scope));
                        view.run_transfer_action(scope, id, action, cx)
                    })),
            );
        }
        if let Some(hint) = task.resume_hint() {
            paths = paths.child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(format!(
                        "{}  {}",
                        words.transfer_checkpoint,
                        bytes_text(hint.offset)
                    ))),
            );
        }
        if actions::recoverable(task) && !self.transfers.can_retry(task) {
            let hint = if task.protocol().is_inband() {
                if locale == Locale::Chinese {
                    "请在终端中重新发起传输。"
                } else {
                    "Start the transfer again from the terminal."
                }
            } else if locale == Locale::Chinese {
                "连接不可用。请重新连接主机后再传输。"
            } else {
                "Connection unavailable. Reconnect to the host before transferring again."
            };
            paths = paths.child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(hint),
            );
        }
        let title = format!(
            "{} · {} · {}",
            self.direction_label(task.direction()),
            self.transfer_host_label(task),
            task.protocol().label()
        );
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .when(scope.is_some(), |pane| {
                pane.bg(theme::swatch(palette::SURFACE))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(metrics.medium_weight())
                            .child(SharedString::from(title)),
                    )
                    .child(
                        components::icon_only_button(
                            if scope.is_some() {
                                Icon::ChevronUp
                            } else {
                                Icon::ChevronRight
                            },
                            metrics,
                        )
                        .id(SharedString::from(format!("{prefix}.close.{id}")))
                        .debug_selector(move || format!("{prefix}.close_details.{index}"))
                        .tooltip(components::tooltip(if locale == Locale::Chinese {
                            "收起详情"
                        } else {
                            "Close details"
                        }))
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.close_transfer_detail(scope, window, cx);
                            },
                        )),
                    ),
            )
            .children(self.task_details_status(scope, index, task, cx))
            .child(paths)
            .child(crate::app::scrollbar::bar(
                SharedString::from(format!("{prefix}.details.scrollbar")),
                scroll.clone(),
            ))
    }
}
