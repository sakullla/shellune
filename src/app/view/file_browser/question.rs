//! Inline file operations. The rows used to draw the form also tell keyboard
//! navigation which part of the form needs to be revealed.
//!
//! The two buttons stay under the rows. Where the form does not fit in its column, the
//! rows scroll and the buttons keep their place, so an answer is never out of reach.
//! What stands around the form gives way before the rows do: a deletion asks for the room
//! its target and its consequence take ([`ShelluneView::files_question_height`]), and no
//! form goes below [`ShelluneView::files_question_min_height`].
use super::*;

type QuestionRows = Vec<(Vec<FilesStop>, Div)>;
const DELETE_VISIBLE_ROWS: usize = 4;
/// The entries that stay in view where the form has little room.
const DELETE_LEAST_ROWS: usize = 1;
/// What a form keeps for its rows whatever else is on screen, before zoom.
const QUESTION_ROWS_MIN_HEIGHT: f32 = 72.0;
/// What drawing each row of a form on whole pixels may add to their height.
const QUESTION_ROUNDING: f32 = 2.0;
/// The two hairlines around a form.
const QUESTION_EDGES: f32 = 2.0;

/// What a deletion says of itself.
struct DeleteWords {
    /// The whole path of one entry, or how many entries of which folder.
    target: String,
    note: String,
    single: bool,
}

impl ShelluneView {
    /// The least height of what a form says above its buttons.
    fn files_question_rows_min_height(&self) -> gpui::Pixels {
        self.metrics().scale(QUESTION_ROWS_MIN_HEIGHT)
    }

    /// The least height of an open form: some of its rows, and both of its buttons.
    pub(super) fn files_question_min_height(&self) -> gpui::Pixels {
        let metrics = self.metrics();
        self.files_question_rows_min_height()
            + metrics.control_height()
            + metrics.space(spacing::TIGHT)
            + metrics.space(spacing::SNUG) * 2.0
            + px(QUESTION_EDGES)
    }

    /// The height an open form asks of what stands around it. A deletion is read before it
    /// is answered: its heading, its target and what goes with it are all in view, and one
    /// entry of a longer list. Only a window too short for that scrolls them.
    pub(super) fn files_question_height(&self, id: SessionId, window: &Window) -> gpui::Pixels {
        let least = self.files_question_min_height();
        let Some(words) = self
            .files_dialog
            .as_ref()
            .filter(|dialog| dialog.session() == id)
            .and_then(|dialog| self.files_delete_words(dialog))
        else {
            return least;
        };
        let metrics = self.metrics();
        let gap = metrics.space(spacing::TIGHT);
        let column = if self.files_side_by_side() {
            self.files_area_width() * 0.5
        } else {
            self.files_area_width()
        };
        // The column's padding and the form's own, with their hairlines.
        let width = (column - metrics.space(spacing::SNUG) * 4.0 - px(QUESTION_EDGES) * 3.0)
            .max(metrics.hit_target());
        let height = |text: &str, size: gpui::Pixels, monospace: bool| {
            let mut style = window.text_style();
            style.font_size = size.into();
            if monospace {
                style.font_family = terminal::monospace_family().into();
            }
            let line = style.line_height_in_pixels(window.rem_size());
            window
                .text_system()
                .shape_text(
                    SharedString::from(text.to_owned()),
                    size,
                    &[style.to_run(text.len())],
                    Some(width),
                    None,
                )
                .map_or(line, |lines| {
                    lines
                        .iter()
                        .fold(px(0.0), |sum, text| sum + text.size(line).height)
                })
        };
        let mut rows = metrics.hit_target()
            + gap
            + height(&words.target, metrics.label_size(), words.single)
            + gap
            + height(&words.note, metrics.caption_size(), false);
        if !words.single {
            rows += gap + metrics.compact_control_height() * DELETE_LEAST_ROWS;
        }
        least - self.files_question_rows_min_height()
            + rows.max(self.files_question_rows_min_height()).ceil()
            + px(QUESTION_ROUNDING)
    }

    /// The target of a deletion and what goes with it, as the form says them.
    fn files_delete_words(&self, dialog: &FilesDialog) -> Option<DeleteWords> {
        let FilesDialog::Delete {
            source,
            directory,
            entries,
            ..
        } = dialog
        else {
            return None;
        };
        let (source, strings) = (*source, self.strings());
        if let [only] = entries.as_ref() {
            let note = match (source, only.is_folder()) {
                (FileSource::Local, true) => strings.files_delete_recursive_local,
                (FileSource::Local, false) => strings.files_delete_file_local,
                (FileSource::Remote, true) => strings.files_delete_recursive,
                (FileSource::Remote, false) => strings.files_delete_file,
            };
            return Some(DeleteWords {
                target: display_path(source, &join_path(directory, &only.name)),
                note: note.to_owned(),
                single: true,
            });
        }
        let folders = dialog.target_folders();
        let label = copy::fill(
            strings.files_delete_many_target,
            &[("count", &entries.len().to_string())],
        );
        Some(DeleteWords {
            target: format!("{label} {}", display_path(source, directory)),
            note: copy::fill(
                strings.files_delete_many_note,
                &[
                    ("files", &entries.len().saturating_sub(folders).to_string()),
                    ("folders", &folders.to_string()),
                ],
            ),
            single: false,
        })
    }

    pub(super) fn files_question(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self
            .files_dialog
            .as_ref()
            .filter(|dialog| dialog.session() == id && dialog.source() == source)?;
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let ux = copy::ux();
        let danger = matches!(dialog, FilesDialog::Delete { .. });
        let tone = if danger { Tone::Danger } else { Tone::Accent };
        let (heading, confirm) = match dialog {
            FilesDialog::NewDirectory { .. } => (strings.files_new, strings.files_create),
            FilesDialog::NewFile { .. } => (words.new_file, strings.files_create),
            FilesDialog::Rename { .. } => (strings.files_rename, strings.files_rename_confirm),
            FilesDialog::Delete { .. } => (strings.files_delete, strings.files_delete_confirm),
            FilesDialog::Upload { .. } => {
                (strings.transfers_upload, strings.transfers_upload_confirm)
            }
            FilesDialog::Download { .. } => (
                strings.transfers_download,
                strings.transfers_download_confirm,
            ),
            FilesDialog::GoTo { .. } => (ux.files_go_to_title, ux.files_go_to_action),
            FilesDialog::SetPermissions { .. } => {
                (strings.files_chmod, strings.files_chmod_confirm)
            }
        };
        let mut rows = vec![(
            Vec::new(),
            components::form_heading(heading, metrics)
                .flex_none()
                .debug_selector(|| "files.question.heading".to_owned()),
        )];
        match dialog {
            FilesDialog::Delete {
                directory, entries, ..
            } => {
                self.files_delete_rows(dialog, directory, entries, &mut rows, cx);
            }
            FilesDialog::Upload { .. } | FilesDialog::Download { .. } => {
                self.files_transfer_rows(dialog, &mut rows, cx);
            }
            _ => {
                if let Some(directory) = dialog.mutation_directory() {
                    let path = match dialog {
                        FilesDialog::Rename { from: name, .. } => join_path(directory, name),
                        FilesDialog::SetPermissions { targets, .. } if targets.len() == 1 => {
                            join_path(directory, &targets[0].name)
                        }
                        _ => directory.to_owned(),
                    };
                    rows.push((
                        Vec::new(),
                        self.files_path_summary(display_path(source, &path)),
                    ));
                    if let FilesDialog::SetPermissions { targets, .. } = dialog
                        && targets.len() > 1
                    {
                        let label = copy::fill(
                            strings.files_chmod_many_target,
                            &[("count", &targets.len().to_string())],
                        );
                        rows.push((
                            Vec::new(),
                            div()
                                .flex_none()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .debug_selector(|| "files.question.chmod.many".to_owned())
                                .child(SharedString::from(label)),
                        ));
                    }
                }
                let label = match dialog {
                    FilesDialog::NewDirectory { .. } => strings.files_new_placeholder,
                    FilesDialog::Rename { .. } => strings.files_rename_placeholder,
                    FilesDialog::SetPermissions { .. } => words.octal_mode,
                    FilesDialog::GoTo { .. } => words.address,
                    _ => words.file_name,
                };
                self.files_input_row(false, label, &mut rows);
                if let FilesDialog::SetPermissions {
                    source,
                    targets,
                    text,
                    ..
                } = dialog
                {
                    let local_unavailable = *source == FileSource::Local && !cfg!(unix);
                    let has_folder = targets.iter().any(PermissionTarget::is_folder);
                    if local_unavailable {
                        rows.push((
                            Vec::new(),
                            div()
                                .flex_none()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .debug_selector(|| {
                                    "files.question.permissions.unavailable".to_owned()
                                })
                                .child(SharedString::from(words.local_permissions_unavailable)),
                        ));
                    } else {
                        let mode =
                            shellune_core::DirEntry::parse_permissions_octal(text).unwrap_or(0);
                        for (group_label, start, selector) in [
                            (words.rwx_owner, 0, "files.question.rwx.owner"),
                            (words.rwx_group, 3, "files.question.rwx.group"),
                            (words.rwx_other, 6, "files.question.rwx.other"),
                        ] {
                            let group = div()
                                .flex()
                                .items_center()
                                .gap(metrics.space(spacing::TIGHT))
                                .debug_selector(move || selector.to_owned())
                                .child(
                                    div()
                                        .w(metrics.scale(FILES_RWX_GROUP_WIDTH))
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(SharedString::from(group_label)),
                                );
                            let mut group = group;
                            for (offset, label) in ["r", "w", "x"].into_iter().enumerate() {
                                let index = start + offset;
                                let mask = FILES_RWX_MASKS[index];
                                let id = FILES_RWX_CHECKBOX_IDS[index];
                                group = group.child(
                                    components::checkbox(id, label, mode & mask != 0, metrics)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.files_toggle_rwx(index, cx)
                                        })),
                                );
                            }
                            rows.push((Vec::new(), group));
                        }
                    }
                    if let Ok(mode) = shellune_core::DirEntry::parse_permissions_octal(text) {
                        let preview = format!(
                            "{} ({})",
                            shellune_core::DirEntry::format_permissions_symbolic(mode),
                            shellune_core::DirEntry::format_permissions_octal(mode)
                        );
                        rows.push((
                            Vec::new(),
                            div()
                                .flex_none()
                                .font_family(terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .debug_selector(|| "files.question.chmod.preview".to_owned())
                                .child(SharedString::from(preview)),
                        ));
                    }
                    if has_folder && !local_unavailable {
                        rows.push((
                            vec![FilesStop::QuestionRecursive],
                            div().flex_none().child(
                                components::checkbox(
                                    "files.question.recursive",
                                    words.recursive_apply,
                                    dialog.recursive(),
                                    metrics,
                                )
                                .min_h(metrics.hit_target())
                                .px(metrics.space(spacing::HAIRLINE))
                                .rounded(metrics.radius_small())
                                .debug_selector(|| "files.question.recursive".to_owned())
                                .track_focus(&self.files_question_recursive_focus)
                                .focus(files_focus_ring)
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.files_toggle_recursive(cx)),
                                ),
                            ),
                        ));
                    }
                }
            }
        }
        let problem = dialog
            .problem()
            .map(|p| problem_text(p, strings))
            .or_else(|| dialog.path_problem().map(|p| path_problem_text(p, strings)));
        if let Some(problem) = problem {
            rows.push((
                Vec::new(),
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "files.question.problem".to_owned())
                    .child(SharedString::from(problem)),
            ));
        }
        let answers = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .justify_end()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                self.text_button(
                    SharedString::from("files.question.cancel"),
                    strings.files_cancel,
                    // A deletion waits for a decision, and both answers are drawn as one.
                    if danger {
                        Variant::Soft
                    } else {
                        Variant::Ghost
                    },
                    cx,
                    |view, cx| view.files_cancel_change(cx),
                )
                .track_focus(&self.files_question_cancel_focus)
                .focus(files_focus_ring),
            )
            .child(
                self.text_button(
                    SharedString::from("files.question.confirm"),
                    confirm,
                    if danger {
                        Variant::Destructive
                    } else {
                        Variant::Primary
                    },
                    cx,
                    |view, cx| view.submit_files_change(cx),
                )
                .track_focus(&self.files_question_confirm_focus)
                .focus(files_focus_ring),
            );
        let stored = self.files_rows.clone();
        let (stops, children): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let scroll = &self.files_question_scroll;
        let measured = scroll.clone();
        // The form takes no more height than its column has, and what it lacks is taken
        // from the rows alone: from a list of entries first, then by scrolling them all.
        Some(
            components::inline_form(tone, metrics)
                .flex_shrink()
                .min_h(self.files_question_min_height())
                .debug_selector(|| "files.question".to_owned())
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_shrink()
                        .min_h(self.files_question_rows_min_height())
                        // As wide as the form with its padding, so the scrollbar stands
                        // beside the rows and a field's glow is not cut.
                        .mx(-metrics.space(spacing::SNUG))
                        // The box that scrolls has just measured its rows.
                        .on_children_prepainted(move |_, window, _cx| {
                            let offset = window.element_offset();
                            let mut rows = stored.borrow_mut();
                            rows.retain(|(at, _, _)| *at != source);
                            for (index, stops) in stops.iter().enumerate() {
                                let Some(row) = measured.bounds_for_item(index) else {
                                    continue;
                                };
                                for stop in stops {
                                    rows.push((
                                        source,
                                        *stop,
                                        gpui::Bounds {
                                            origin: row.origin - offset,
                                            size: row.size,
                                        },
                                    ));
                                }
                            }
                        })
                        .child(
                            div()
                                .id("files.question.rows")
                                .debug_selector(|| "files.question.rows".to_owned())
                                .flex()
                                .flex_col()
                                .flex_shrink()
                                .min_h_0()
                                .gap(metrics.space(spacing::TIGHT))
                                .px(metrics.space(spacing::SNUG))
                                .overflow_y_scroll()
                                .track_scroll(scroll)
                                .children(children),
                        )
                        .child(crate::app::scrollbar::bar(
                            "files.question.scrollbar",
                            scroll.clone(),
                        )),
                )
                .child(answers),
        )
    }

    fn files_path_summary(&self, text: String) -> Div {
        let metrics = self.metrics();
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .debug_selector(|| "files.question.target".to_owned())
            .child(
                div()
                    .id("files.question.target.path")
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .line_clamp(2)
                    .font_family(terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(SharedString::from(text.clone())))
                    .child(SharedString::from(text)),
            )
    }

    fn files_input_row(&self, remote: bool, label: &'static str, rows: &mut QuestionRows) {
        let (stop, selector, field) = if remote {
            (
                FilesStop::QuestionRemote,
                "files.question.remote",
                &self.files_remote_field,
            )
        } else {
            (
                FilesStop::QuestionLocal,
                "files.question.input",
                &self.files_field,
            )
        };
        if let Some(field) = field {
            let metrics = self.metrics();
            rows.push((
                vec![stop],
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        components::form_label(label, metrics)
                            .debug_selector(move || format!("{selector}.label")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(move || selector.to_owned())
                            .child(field.clone()),
                    ),
            ));
        }
    }

    fn files_transfer_rows(
        &self,
        dialog: &FilesDialog,
        rows: &mut QuestionRows,
        cx: &mut Context<Self>,
    ) {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let Some(chosen) = dialog.protocol() else {
            return;
        };
        let destination = match dialog {
            FilesDialog::Upload {
                text,
                directory,
                recursive,
                ..
            } => {
                self.files_input_row(
                    false,
                    if *recursive {
                        words.local_destination
                    } else {
                        words.source_path
                    },
                    rows,
                );
                self.files_input_row(true, strings.transfers_remote_directory, rows);
                file_name(text)
                    .filter(|_| !directory.trim().is_empty())
                    .map(|name| join_path(directory, name))
            }
            FilesDialog::Download { text, remote, .. } => {
                self.files_input_row(true, strings.transfers_remote_path, rows);
                self.files_input_row(false, words.local_destination, rows);
                file_name(remote)
                    .filter(|_| !text.trim().is_empty())
                    .map(|name| {
                        crate::app::transfers::local_path(std::path::Path::new(text.trim()), name)
                            .to_string_lossy()
                            .into_owned()
                    })
            }
            _ => return,
        };
        if let Some(path) = destination {
            rows.push((
                Vec::new(),
                self.files_path_summary(copy::fill(strings.transfers_lands_at, &[("path", &path)])),
            ));
        }
        let unavailable = self.files_failed_for_want_of_sftp(dialog.session())
            && chosen != TransferProtocol::Sftp;
        let mut stops = Vec::new();
        let mut choices =
            components::segmented(metrics).debug_selector(|| "files.question.protocol".to_owned());
        for (protocol, label, stop, selector, focus) in [
            (
                TransferProtocol::Sftp,
                strings.transfers_protocol_sftp,
                FilesStop::QuestionSftp,
                "files.question.protocol.sftp",
                &self.files_question_sftp_focus,
            ),
            (
                TransferProtocol::Scp,
                strings.transfers_protocol_scp,
                FilesStop::QuestionScp,
                "files.question.protocol.scp",
                &self.files_question_scp_focus,
            ),
        ] {
            let button = components::segment(label, chosen == protocol, metrics)
                .id(selector)
                .debug_selector(move || selector.to_owned());
            if unavailable && protocol == TransferProtocol::Sftp {
                choices = choices.child(
                    button
                        .cursor_default()
                        .text_color(theme::swatch(palette::DISABLED_TEXT))
                        .tooltip(components::tooltip(words.unavailable_title)),
                );
            } else {
                stops.push(stop);
                choices =
                    choices.child(button.track_focus(focus).focus(files_focus_ring).on_click(
                        cx.listener(move |view, _, _, cx| view.files_choose_protocol(protocol, cx)),
                    ));
            }
        }
        rows.push((
            stops,
            div()
                .flex()
                .flex_none()
                .min_w_0()
                .items_center()
                .justify_between()
                .child(components::form_label(strings.transfers_protocol, metrics))
                .child(choices),
        ));
        if chosen == TransferProtocol::Scp {
            rows.push((
                Vec::new(),
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "files.question.protocol.note".to_owned())
                    .child(SharedString::from(strings.transfers_protocol_note)),
            ));
        }
        if chosen.copies_directories() {
            rows.push((
                vec![FilesStop::QuestionRecursive],
                div().flex_none().child(
                    components::checkbox(
                        "files.question.recursive",
                        strings.transfers_recursive,
                        dialog.recursive(),
                        metrics,
                    )
                    .min_h(metrics.hit_target())
                    .px(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_small())
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .debug_selector(|| "files.question.recursive".to_owned())
                    .track_focus(&self.files_question_recursive_focus)
                    .focus(files_focus_ring)
                    .on_click(cx.listener(|view, _, _, cx| view.files_toggle_recursive(cx))),
                ),
            ));
        }
    }

    fn files_delete_rows(
        &self,
        dialog: &FilesDialog,
        directory: &str,
        entries: &Rc<[DeleteTarget]>,
        rows: &mut QuestionRows,
        cx: &mut Context<Self>,
    ) {
        let metrics = self.metrics();
        let strings = self.strings();
        let source = dialog.source();
        let warning = |text: String| {
            div()
                .flex_none()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(Tone::Danger.text())
                .debug_selector(|| "files.question.note".to_owned())
                .child(SharedString::from(text))
        };
        let Some(words) = self.files_delete_words(dialog) else {
            return;
        };
        if let [only] = entries.as_ref() {
            // The heading says what kind of entry goes, which leaves its row to the path.
            if let Some((stops, heading)) = rows.pop() {
                let kind = div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "files.question.kind".to_owned())
                    .child(SharedString::from(format!(
                        "{} · {}",
                        strings.files_kind_label,
                        kind_label(only.kind, strings)
                    )));
                rows.push((stops, heading.child(kind)));
            }
            // A destructive action always shows the full target, including
            // its final component.
            rows.push((
                Vec::new(),
                div()
                    .flex_none()
                    .whitespace_normal()
                    .font_family(terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "files.question.target".to_owned())
                    .child(SharedString::from(words.target)),
            ));
            rows.push((Vec::new(), warning(words.note)));
        } else {
            let count = entries.len();
            rows.push((
                Vec::new(),
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "files.question.target".to_owned())
                    .child(SharedString::from(words.target)),
            ));
            // What goes with the entries is said before them: a long list scrolls, and
            // the consequence stays in view.
            rows.push((Vec::new(), warning(words.note)));
            let items = entries.clone();
            let directory = directory.to_owned();
            let height = metrics.compact_control_height();
            let scroll = &self.files_delete_scroll;
            let list = gpui::uniform_list(
                "files.question.items",
                count,
                cx.processor(move |_view, range: std::ops::Range<usize>, _window, _cx| {
                    range
                        .map(|index| {
                            let entry = &items[index];
                            let path = display_path(source, &join_path(&directory, &entry.name));
                            div()
                                .flex()
                                .items_center()
                                .h(height)
                                .w_full()
                                .min_w_0()
                                // Beside the scrollbar, not under it.
                                .pr(metrics.space(spacing::SNUG))
                                .gap(metrics.space(spacing::TIGHT))
                                .text_size(metrics.label_size())
                                .debug_selector(move || format!("files.question.item.{index}"))
                                .child(icons::icon(
                                    if entry.is_folder() {
                                        Icon::Folder
                                    } else {
                                        Icon::File
                                    },
                                    metrics.small_icon_size(),
                                    theme::swatch(palette::TEXT_SECONDARY),
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .id(SharedString::from(format!(
                                            "files.question.item.path.{index}"
                                        )))
                                        .tooltip(components::tooltip(SharedString::from(path)))
                                        .child(SharedString::from(entry.name.clone())),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(SharedString::from(kind_label(entry.kind, strings))),
                                )
                        })
                        .collect()
                }),
            )
            .flex_1()
            .min_h_0()
            .track_scroll(scroll.clone())
            .debug_selector(|| "files.question.items".to_owned());
            rows.push((
                Vec::new(),
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_shrink()
                    .w_full()
                    .h(height * count.min(DELETE_VISIBLE_ROWS))
                    .min_h(height * DELETE_LEAST_ROWS)
                    .child(list)
                    .child(crate::app::scrollbar::for_list(
                        "files.question.items.scrollbar",
                        scroll,
                    )),
            ));
        }
    }
}
