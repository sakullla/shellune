//! Inline remote name search above the file list (R6).
//!
//! Opens directly above the listing without replacing the path breadcrumbs or
//! imposing a 2-step confirmation screen. Typing streams matches after a short
//! debounce or immediately on Enter / clicking Search; results stream into a
//! virtualized `uniform_list` with 1-click jump back to the containing folder.
use super::*;
use crate::app::files::search::{FileSearch, Phase};

/// Debounce delay before live-typing inside the inline remote search bar starts streaming.
const INLINE_SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);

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
        let initial_non_empty = !filter.trim().is_empty();
        let field = cx.new(|cx| {
            let mut field = TextField::with_text(placeholder, filter, cx);
            field.set_clearable(true, cx);
            field
        });
        let sub = cx.observe(&field, move |view, field, cx| {
            let text = field.read(cx).text().to_owned();
            view.on_file_search_input_changed(id, text, cx);
        });
        self.files_search_subs.insert(id, sub);
        self.files_search_inputs.insert(id, field);
        self.files_search_scroll = UniformListScrollHandle::new();
        self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
        if initial_non_empty {
            self.schedule_inline_file_search(id, cx);
        }
        self.files_focus_stop(FileSource::Remote, FilesStop::Filter, window, cx);
        cx.notify();
    }

    pub(super) fn on_file_search_input_changed(
        &mut self,
        id: SessionId,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.files.search(id) else {
            return;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
            if search.phase != Phase::Confirm {
                self.files.close_search(id);
                let _ = self.files.prepare_search(id);
                cx.notify();
            }
            return;
        }
        if search.phase != Phase::Confirm && search.query.trim() == trimmed {
            return;
        }
        self.schedule_inline_file_search(id, cx);
    }

    fn schedule_inline_file_search(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
        let token = self.files_search_debounce_token;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(INLINE_SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| {
                if view.files_search_debounce_token != token {
                    return;
                }
                if view.active == Some(id) && view.files.search(id).is_some() {
                    view.start_file_search_inner(id, false, cx);
                }
            });
        })
        .detach();
    }

    fn start_file_search(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.start_file_search_inner(id, true, cx);
    }

    fn start_file_search_inner(
        &mut self,
        id: SessionId,
        toast_when_empty: bool,
        cx: &mut Context<Self>,
    ) {
        self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
        let Some(field) = self.files_search_inputs.get(&id) else {
            return;
        };
        let name = field.read(cx).text().to_owned();
        if name.trim().is_empty() {
            if toast_when_empty {
                self.toast(
                    Tone::Info,
                    copy::file_search::for_locale(self.workspace.locale()).prompt,
                    None,
                    cx,
                );
            }
            cx.notify();
            return;
        }
        if self
            .files
            .search(id)
            .is_some_and(|search| search.phase != Phase::Confirm)
        {
            self.files.close_search(id);
            if !self.files.prepare_search(id) {
                cx.notify();
                return;
            }
        }
        if self.files.start_search(id, &name) {
            self.files_search_scroll = UniformListScrollHandle::new();
            self.watch_files(cx);
        } else if toast_when_empty {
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
        self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
        self.files_search_subs.remove(&id);
        self.files.close_search(id);
        self.files_search_inputs.remove(&id);
        self.restore_files_focus(FileSource::Remote, cx);
    }

    fn reveal_file_hit(&mut self, id: SessionId, index: usize, cx: &mut Context<Self>) {
        if self.active == Some(id) && self.files.locate_hit(id, index) {
            self.files_search_debounce_token = self.files_search_debounce_token.wrapping_add(1);
            self.files_search_subs.remove(&id);
            self.files_search_inputs.remove(&id);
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
                let rows = self.files.rows(session, FileSource::Remote);
                let index = self
                    .files
                    .selected(session, FileSource::Remote)
                    .and_then(|selected| rows.iter().position(|row| row.name() == selected));
                if let Some(index) = index {
                    self.files_select_row(session, FileSource::Remote, index, cx);
                }
            }
        }
    }

    pub(super) fn remote_search_key(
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
        let input_focused = self
            .files_search_inputs
            .get(&id)
            .is_some_and(|field| field.read(cx).focus_handle().is_focused(window));
        let input_dirty = self
            .files_search_inputs
            .get(&id)
            .is_some_and(|field| field.read(cx).text().trim() != search.query.trim());
        match key {
            "enter" => {
                if search.phase == Phase::Confirm || (input_focused && input_dirty) {
                    self.start_file_search(id, cx);
                } else if let Some(index) = search.cursor {
                    self.reveal_file_hit(id, index, cx);
                } else if !search.matches.is_empty() && !input_focused {
                    self.reveal_file_hit(id, 0, cx);
                } else {
                    self.start_file_search(id, cx);
                }
            }
            "space" if !input_focused && search.phase == Phase::Running => {
                self.files.stop_search(id);
            }
            "up" | "down" if search.phase != Phase::Confirm && !search.matches.is_empty() => {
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

    /// Lightweight inline search bar rendered directly above the remote file list (R6).
    ///
    /// Keeps the header and path breadcrumbs visible at all times and streams matches
    /// directly without a blocking 2-step confirmation page.
    pub(super) fn remote_search_inline_bar(
        &self,
        id: SessionId,
        search: &FileSearch,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let words = copy::file_search::for_locale(self.workspace.locale());
        let field = self.files_search_inputs.get(&id).cloned();

        let mut input_row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(icons::icon(
                Icon::Search,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_SECONDARY),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "files.search.input".to_owned())
                    .children(field),
            );
        if search.phase == Phase::Running {
            input_row = input_row.child(
                self.text_button(
                    "files.search.stop".into(),
                    words.stop,
                    Variant::Secondary,
                    cx,
                    move |view, cx| {
                        view.files.stop_search(id);
                        cx.notify();
                    },
                )
                .min_h(metrics.hit_target()),
            );
        } else {
            input_row = input_row.child(
                self.text_button(
                    "files.search.start".into(),
                    words.start,
                    Variant::Primary,
                    cx,
                    move |view, cx| view.start_file_search(id, cx),
                )
                .min_h(metrics.hit_target()),
            );
        }
        input_row = input_row.child(
            self.row_icon_button(
                "files.search.back".into(),
                Icon::Close,
                words.close,
                false,
                cx,
                move |view, cx| view.leave_file_search(id, cx),
            )
            .size(metrics.hit_target()),
        );

        let mut bar = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE))
            .bg(theme::swatch(palette::SURFACE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "files.search.panel".to_owned())
            .child(input_row);

        if search.phase != Phase::Confirm {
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
            bar = bar.child(
                div()
                    .id("files.search.status")
                    .debug_selector(|| "files.search.status".to_owned())
                    .min_w_0()
                    .w_full()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(summary.clone()))
                    .child(SharedString::from(summary)),
            );
            if search.skipped > 0 {
                let mut error =
                    copy::fill(words.skipped, &[("count", &search.skipped.to_string())]);
                if let Some((path, failure)) = &search.first_error {
                    error.push_str(&format!(
                        " · {path} · {}",
                        browse_failure_text(failure, FileSource::Remote, self.workspace.locale())
                    ));
                }
                bar = bar.child(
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
        }
        bar
    }

    /// Virtualized streaming matches list shown beneath the inline remote search bar (R6).
    pub(super) fn remote_search_results_body(
        &self,
        id: SessionId,
        search: &FileSearch,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let metrics = self.metrics();
        let words = copy::file_search::for_locale(self.workspace.locale());
        if search.matches.is_empty() {
            let message = match search.phase {
                Phase::Running => words.running,
                Phase::Disconnected => words.disconnected,
                _ => words.empty,
            };
            return div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h(metrics.list_row_height() * 2.0)
                .items_center()
                .justify_center()
                .px(metrics.space(spacing::BASE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(message)
                .into_any_element();
        }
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
                                .px(metrics.space(spacing::TIGHT))
                                .rounded(metrics.radius_small())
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
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .child(list)
            .into_any_element()
    }
}
