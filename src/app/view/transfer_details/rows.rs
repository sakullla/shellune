use super::*;
use crate::app::components::ControlState;

/// A row of the file view's list, which has two lines, before zoom.
const STRIP_ROW_HEIGHT: f32 = 56.0;
/// The progress bar of a row, before zoom.
pub(super) const PROGRESS_WIDTH: f32 = 96.0;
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
    pub(super) fn transfer_list_roomy(&self) -> bool {
        let share = if self.inspected_transfer(None).is_some() {
            1.0 - DETAILS_SHARE
        } else {
            1.0
        };
        self.bottom_drawer_width() * share >= self.metrics().scale(ROOMY_LIST_WIDTH)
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
                Action::Rename => Some(if locale == Locale::Chinese {
                    "保留两个文件，新内容以编号副本保存"
                } else {
                    "Keep both files; the new copy is saved under a numbered name"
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
                        Action::KeepAll => Variant::Ghost,
                        // The other answers to a file that is already there.
                        Action::Keep | Action::Rename => Variant::Soft,
                        _ => Variant::Ghost,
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
    pub(super) fn task_status(&self, task: &Transfer) -> (String, String, bool) {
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
            let (local, remote) = self.transfer_conflict_lines(task);
            format!(
                "{} · {}\n{local}\n{remote}",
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

    /// Whether the answers for a whole batch have room on the task's row. Where they do
    /// not, its details have them.
    fn transfer_batch_fits(&self, scope: Scope, task: &Transfer) -> bool {
        if scope.is_none() {
            return self.transfer_list_roomy();
        }
        let metrics = self.metrics();
        let insets = metrics.space(spacing::TIGHT + spacing::SNUG) * 2.0
            + px(components::HAIRLINE_WIDTH) * 2.0;
        let needed = self
            .task_actions(task, false)
            .into_iter()
            .fold(insets, |sum, action| {
                let label = action.label(task, self.strings(), self.workspace.locale());
                sum + components::compact_label_reserved_width(label, metrics)
                    + metrics.space(spacing::HAIRLINE)
            });
        needed <= self.files_area_width()
    }

    /// Which way a task goes and what it moves; `note` is a quiet word after the name.
    pub(super) fn task_name(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        note: Option<String>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let title = file_name(task.source()).unwrap_or(task.source()).to_owned();
        let arrow = if task.direction() == TransferDirection::Upload {
            Icon::Upload
        } else {
            Icon::Download
        };
        div()
            .id(SharedString::from(format!(
                "{prefix}.details.{}",
                task.id()
            )))
            .debug_selector(move || format!("{prefix}.details.{index}"))
            .flex()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .tooltip(components::tooltip(format!(
                "{} · {} · {}\n{} → {}",
                self.direction_label(task.direction()),
                self.transfer_host_label(task),
                task.protocol().label(),
                task.source(),
                task.destination()
            )))
            .child(
                icons::icon(
                    arrow,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )
                .flex_none(),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(move || format!("{prefix}.name.{index}"))
                    .child(components::line_text(title)),
            )
            .children(note.map(|note| {
                div()
                    .min_w_0()
                    .max_w(gpui::relative(0.4))
                    .flex_shrink()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.protocol.{index}"))
                    .child(components::line_text(note))
            }))
    }

    /// How far a task is: the mark of its state, told apart by shape, and `words`.
    pub(super) fn task_state(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        words: String,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let tone = Tone::for_transfer_state(task.state());
        let (_, description, _) = self.task_status(task);
        div()
            .id(SharedString::from(format!("{prefix}.line.{}", task.id())))
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(tone.text())
            .tooltip(components::tooltip(description))
            .child(components::status_dot(tone, metrics))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .debug_selector(move || format!("{prefix}.state.{index}"))
                    .child(components::line_text(words)),
            )
    }

    /// The state of a task in the words one line has room for.
    pub(super) fn task_words(&self, task: &Transfer, roomy: bool) -> String {
        let asks =
            task.state().is_awaiting_overwrite() && self.transfers.pending_decision(task).is_none();
        match task_share(task) {
            Some(permille) if !roomy => format!("{}%", permille / 10),
            // The file is named beside it; its whole path is in the tooltip and details.
            _ if asks => self.strings().transfers_overwrite_question.to_owned(),
            _ => self.task_status(task).0,
        }
    }

    /// The bar of a task that is part of the way there, `width` before zoom.
    pub(super) fn task_progress(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        width: f32,
    ) -> Option<Div> {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let permille = task_share(task)?;
        Some(
            div()
                .flex_none()
                .w(metrics.scale(width))
                .debug_selector(move || format!("{prefix}.progress.{index}"))
                .child(components::progress_bar(
                    SharedString::from(format!("{prefix}.progress.bar.{}", task.id())),
                    components::Progress::Determinate(f32::from(permille) / 1000.0),
                    metrics,
                )),
        )
    }

    /// One task of a list: what, where and how far, then what can be done.
    ///
    /// The drawer's queue has it on one line; the file view's narrow column puts the
    /// progress, or the answers to a file that is already there, on a second one. What a
    /// task needs from the user stays in view; removing its record and showing its file
    /// wait for the pointer or the cursor.
    pub(super) fn task_row(
        &self,
        scope: Scope,
        index: usize,
        task: &Transfer,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let prefix = prefix(scope);
        let id = task.id();
        let stacked = scope.is_some();
        let roomy = !stacked && self.transfer_list_roomy();
        let conflict =
            task.state().is_awaiting_overwrite() && self.transfers.pending_decision(task).is_none();
        let (status, _, offline) = self.task_status(task);
        let status = if stacked {
            status
        } else {
            self.task_words(task, roomy)
        };
        // The protocol matters only where it is not the usual one, and the file view
        // already says which host it shows.
        let protocol = (task.protocol() != shellune_core::TransferProtocol::Sftp)
            .then(|| task.protocol().label().to_owned());
        let note = if stacked {
            protocol
        } else {
            let host = self.transfer_host_label(task);
            roomy.then(|| match protocol {
                Some(protocol) => format!("{host} · {protocol}"),
                None => host,
            })
        };
        let name = self.task_name(scope, index, task, note).flex_1();
        let progress = self.task_progress(
            scope,
            index,
            task,
            if roomy || stacked {
                PROGRESS_WIDTH
            } else {
                PROGRESS_WIDTH / 2.0
            },
        );
        let state = self.task_state(scope, index, task, status).when(
            offline && (roomy || stacked),
            |state| {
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
            },
        );
        let batch = self.transfer_batch_fits(scope, task);
        let (quiet, kept): (Vec<_>, Vec<_>) = self
            .task_actions(task, false)
            .into_iter()
            .filter(|action| batch || !action.whole_batch())
            .partition(|action| matches!(action, Action::Remove | Action::Reveal));
        let selected = self.transfer_inspection.cursor(scope, id).is_some();
        let kept = (!kept.is_empty()).then(|| {
            self.task_buttons(scope, index, task, kept, cx)
                .when(conflict, |kept| {
                    kept.debug_selector(move || format!("{prefix}.overwrite.{index}"))
                })
        });
        let quiet = (!quiet.is_empty()).then(|| {
            components::RevealedActions::new(
                format!("{prefix}.actions.{id}"),
                components::ROW_GROUP,
                components::Attention {
                    selected,
                    ..components::Attention::default()
                },
                self.task_buttons(scope, index, task, quiet, cx),
            )
        });
        let frame = components::compact_row_frame(
            if selected {
                ControlState::Selected
            } else {
                ControlState::Resting
            },
            false,
            metrics,
        )
        .id(SharedString::from(format!("{prefix}.task.{id}")))
        .debug_selector(move || format!("{prefix}.row.{index}"))
        .h(self.transfer_row_height(scope))
        .overflow_hidden()
        .text_size(metrics.caption_size())
        .cursor_pointer()
        .when(conflict && !selected, |row| {
            row.bg(Tone::Warning.chip_background())
        })
        .on_click(cx.listener(move |view, _, window, cx| {
            view.toggle_transfer_detail(scope, id, window, cx);
        }));
        if !stacked {
            return frame
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_transfer_menu(id, event.position, window, cx);
                    }),
                )
                .child(name)
                .children(progress)
                .child(state.max_w(gpui::relative(0.46)))
                .children(kept)
                .children(quiet);
        }
        let line = || {
            div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
        };
        let (first, second) = if conflict {
            (
                line()
                    .child(name.flex_shrink())
                    .child(state.max_w(gpui::relative(0.6))),
                line().children(kept),
            )
        } else {
            (
                line().child(name).children(kept).children(quiet),
                line().children(progress).child(state.flex_1()),
            )
        };
        frame
            .flex_col()
            .items_start()
            .justify_center()
            .gap(px(0.0))
            .child(first)
            .child(second)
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
        let metrics = self.metrics();
        let fits = self.transfer_batch_fits(scope, task);
        let batch: Vec<_> = self
            .task_actions(task, false)
            .into_iter()
            .filter(|action| action.whole_batch() && !fits)
            .collect();
        // In the file view the row stands right above, with its state in full width.
        let status = scope.is_none().then(|| self.task_status(task).0);
        if status.is_none() && batch.is_empty() {
            return None;
        }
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
                .children(status.map(|status| {
                    div()
                        .whitespace_normal()
                        .text_color(Tone::for_transfer_state(task.state()).text())
                        .child(components::line_text(status))
                }))
                .when(!batch.is_empty(), |details| {
                    details.child(self.task_buttons(scope, index, task, batch, cx).flex_wrap())
                }),
        )
    }

    /// The local and remote sizes and modification times of a conflict (R4).
    ///
    /// A value the protocol did not report reads as unknown rather than being guessed
    /// from the other side. The source is the local file for an upload and the remote
    /// file for a download; the existing target is the other side.
    fn transfer_conflict_lines(&self, task: &Transfer) -> (String, String) {
        let locale = self.workspace.locale();
        let words = copy::sftp_ux::sftp_ux_for(locale);
        let size = |value: Option<u64>| {
            value.map_or_else(|| words.conflict_unknown.to_owned(), human_size)
        };
        let modified = |value: Option<u64>| {
            value.map_or_else(
                || words.conflict_unknown.to_owned(),
                |seconds| copy::relative_time(seconds, crate::app::remote::now_unix(), locale),
            )
        };
        let source_size = task.state().total();
        let source_modified = task.conflict_source_modified();
        let existing_size = task.conflict_existing_size();
        let existing_modified = task.conflict_existing_modified();
        let (local_size, local_modified, remote_size, remote_modified) =
            if task.direction() == TransferDirection::Upload {
                (
                    source_size,
                    source_modified,
                    existing_size,
                    existing_modified,
                )
            } else {
                (
                    existing_size,
                    existing_modified,
                    source_size,
                    source_modified,
                )
            };
        let local = copy::fill(
            words.conflict_local_line,
            &[
                ("size", &size(local_size)),
                ("modified", &modified(local_modified)),
            ],
        );
        let remote = copy::fill(
            words.conflict_remote_line,
            &[
                ("size", &size(remote_size)),
                ("modified", &modified(remote_modified)),
            ],
        );
        (local, remote)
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
        if task.state().is_awaiting_overwrite() {
            let (local, remote) = self.transfer_conflict_lines(task);
            for (side, text) in [("local", local), ("remote", remote)] {
                let selector = format!("{prefix}.conflict.{side}.{index}");
                paths = paths.child(
                    div()
                        .flex_none()
                        .whitespace_normal()
                        .px(metrics.space(spacing::TIGHT))
                        .debug_selector(move || selector.clone())
                        .child(SharedString::from(text)),
                );
            }
        }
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

/// How far a task that is under way has got, in thousandths.
fn task_share(task: &Transfer) -> Option<u16> {
    matches!(
        task.state(),
        TransferState::Running { .. } | TransferState::Paused { .. }
    )
    .then(|| task.state().permille())
    .flatten()
}
