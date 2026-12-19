//! Remote name search. The root shown on the confirmation screen stays
//! fixed even if the shell reports a different directory during a search.
use super::*;
use crate::app::files::search::{FileSearch, Phase};

impl ShelluneView {
    pub(super) fn prepare_file_search(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active != Some(id) || !self.files.prepare_search(id) {
            return;
        }
        self.files.cancel_bookmark(id, FileSource::Remote);
        self.close_files_question_for(id, FileSource::Remote);
        let placeholder = copy::file_search::for_locale(self.workspace.locale()).name;
        let filter = self
            .files
            .filter_of(id, FileSource::Remote)
            .unwrap_or_default();
        let field = cx.new(|cx| {
            let mut field = TextField::with_text(placeholder, filter, cx);
            field.set_clearable(true, cx);
            field
        });
        self.files_search_inputs.insert(id, field);
        self.files_search_scroll = UniformListScrollHandle::new();
        self.files_focus_stop(FileSource::Remote, FilesStop::Filter, window, cx);
        cx.notify();
    }

    fn start_file_search(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Some(field) = self.files_search_inputs.get(&id) else {
            return;
        };
        let name = field.read(cx).text();
        if self.files.start_search(id, name) {
            self.files_search_inputs.remove(&id);
            self.files_panel_focus_pending = Some(FileSource::Remote);
            self.watch_files(cx);
        } else {
            self.toast(
                Tone::Info,
                copy::file_search::for_locale(self.workspace.locale()).prompt,
                None,
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn leave_file_search(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.files.close_search(id);
        self.files_search_inputs.remove(&id);
        self.restore_files_focus(FileSource::Remote, cx);
    }

    fn reveal_file_hit(&mut self, id: SessionId, index: usize, cx: &mut Context<Self>) {
        if self.active == Some(id) && self.files.locate_hit(id, index) {
            self.restore_files_focus(FileSource::Remote, cx);
        }
    }

    pub(super) fn sync_file_listings(&mut self, cx: &mut Context<Self>) {
        // A different successful directory clears the previous directory's
        // filter in the model. Keep the actual editable field in sync too.
        for (&(session, source), field) in &self.files_filter_fields {
            if let Some(filter) = self.files.filter_of(session, source)
                && field.read(cx).text() != filter
            {
                field.update(cx, |field, cx| field.set_text(filter, cx));
            }
        }
        for (session, path, present) in self.files.take_reveals() {
            if !present {
                self.toast(
                    Tone::Warning,
                    copy::file_search::for_locale(self.workspace.locale()).gone,
                    Some(path),
                    cx,
                );
            } else if self.active == Some(session) {
                let names = self.files_entry_names(session, FileSource::Remote);
                if let Some(selected) = self.files.selected(session, FileSource::Remote)
                    && let Some(index) = names.iter().position(|n| n == selected)
                {
                    self.files_select_row(session, FileSource::Remote, &names, index, cx);
                }
            }
        }
    }

    fn remote_search_key(
        &mut self,
        id: SessionId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.files.search(id) else {
            return;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform {
            self.files_step_stop(id, if modifiers.shift { -1 } else { 1 }, window, cx);
            cx.stop_propagation();
            return;
        }
        if modifiers.modified() {
            return;
        }
        match key {
            "enter" if search.phase == Phase::Confirm => self.start_file_search(id, cx),
            "enter" if let Some(index) = search.cursor => self.reveal_file_hit(id, index, cx),
            "space" if search.phase == Phase::Running => self.files.stop_search(id),
            "up" | "down" if search.phase != Phase::Confirm => {
                if let Some(index) = self.files.move_search_cursor(id, key == "down") {
                    self.files_search_scroll
                        .scroll_to_item(index, gpui::ScrollStrategy::Center);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn remote_search_panel(
        &self,
        id: SessionId,
        search: &FileSearch,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let words = copy::file_search::for_locale(self.workspace.locale());
        let heading = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .flex_none()
            .child(icons::icon(
                Icon::Search,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_SECONDARY),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(metrics.medium_weight())
                    .child(words.title),
            )
            .child(self.row_icon_button(
                "files.search.back".into(),
                Icon::Close,
                words.close,
                false,
                cx,
                move |view, cx| view.leave_file_search(id, cx),
            ));
        let host = self
            .files
            .browser(id)
            .map(|browser| browser.host())
            .unwrap_or_default();
        let location = format!("{host} · {}", search.root);
        let mut panel = div()
            .id("files.search.panel")
            .debug_selector(|| "files.search.panel".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .overflow_y_scroll()
            .track_focus(&self.files_remote_focus)
            .capture_key_down(cx.listener(move |view, event, window, cx| {
                view.remote_search_key(id, event, window, cx)
            }))
            .child(heading)
            .child(
                div()
                    .id("files.search.root")
                    .flex_none()
                    .truncate()
                    .font_family(terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .tooltip(components::tooltip(location.clone()))
                    .child(SharedString::from(location)),
            );
        if search.phase == Phase::Confirm {
            let field = self.files_search_inputs.get(&id).cloned();
            return panel
                .child(
                    div()
                        .flex_none()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(words.prompt),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "files.search.input".to_owned())
                                .children(field),
                        )
                        .child(self.text_button(
                            "files.search.start".into(),
                            words.start,
                            Variant::Primary,
                            cx,
                            move |view, cx| view.start_file_search(id, cx),
                        )),
                );
        }
        let status = match search.phase {
            Phase::Running => words.running,
            Phase::Complete if search.matches.is_empty() && search.skipped == 0 => words.empty,
            Phase::Complete => words.complete,
            Phase::Stopped => words.stopped,
            Phase::Disconnected => words.disconnected,
            Phase::Limited => words.limited,
            Phase::Confirm => unreachable!(),
        };
        let summary = format!("{} · {} · {}", status, search.matches.len(), search.query);
        let mut summary_row = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .id("files.search.status")
                    .debug_selector(|| "files.search.status".to_owned())
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .tooltip(components::tooltip(summary.clone()))
                    .child(SharedString::from(summary)),
            );
        if search.phase == Phase::Running {
            summary_row = summary_row.child(self.text_button(
                "files.search.stop".into(),
                words.stop,
                Variant::Secondary,
                cx,
                move |view, cx| {
                    view.files.stop_search(id);
                    cx.notify();
                },
            ));
        }
        panel = panel.child(summary_row);
        if search.skipped > 0 {
            let mut error = copy::fill(words.skipped, &[("count", &search.skipped.to_string())]);
            if let Some((path, failure)) = &search.first_error {
                error.push_str(&format!(
                    " · {path} · {}",
                    browse_failure_text(failure, FileSource::Remote, self.strings())
                ));
            }
            panel = panel.child(
                div()
                    .id("files.search.skipped")
                    .flex_none()
                    .truncate()
                    .debug_selector(|| "files.search.skipped".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(error.clone()))
                    .child(SharedString::from(error)),
            );
        }
        if !search.matches.is_empty() {
            let list = gpui::uniform_list(
                "files.search.results",
                search.matches.len(),
                cx.processor(move |view, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .filter_map(|index| {
                            let search = view.files.search(id)?;
                            let hit = search.matches.get(index)?;
                            let text = SharedString::from(hit.relative.clone());
                            let tip = format!("{} · {}", words.locate, hit.relative);
                            Some(
                                div()
                                    .id(("files.search.hit", index))
                                    .debug_selector(move || format!("files.search.hit.{index}"))
                                    .flex()
                                    .items_center()
                                    .w_full()
                                    .min_w_0()
                                    .h(metrics.list_row_height())
                                    .px(metrics.scale(spacing::TIGHT))
                                    .rounded(px(radius::SMALL))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                                    .when(search.cursor == Some(index), |s| {
                                        s.bg(theme::swatch(palette::SURFACE_SELECTED))
                                    })
                                    .tooltip(components::tooltip(tip))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(terminal::monospace_family())
                                            .text_size(metrics.label_size())
                                            .child(text),
                                    )
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.reveal_file_hit(id, index, cx)
                                    })),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(self.files_search_scroll.clone())
            .flex_1()
            .min_h(metrics.list_row_height() * 2.0);
            panel = panel.child(list);
        }
        panel
    }
}
