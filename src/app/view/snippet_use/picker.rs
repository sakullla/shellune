//! Shared chooser for a terminal or one batch step. Keep the query, cursor
//! and ranked indices together so typing, paging and clicking use the same rows.

use super::*;
use crate::app::snippets::SnippetLibrary;

const WIDTH: f32 = 656.;
const VISIBLE_ROWS: usize = 7;
const RESERVED_HEIGHT: f32 = 202.;

impl SnippetPicker {
    fn selected_id(&self, library: &SnippetLibrary) -> Option<SnippetId> {
        let index = self.results.get(self.cursor)?;
        library.snippets().get(*index).map(|row| row.id())
    }

    pub(super) fn refresh(&mut self, library: &SnippetLibrary, selected: Option<SnippetId>) {
        self.results = library.search_indices(&self.query).into();
        self.cursor = selected
            .and_then(|id| {
                self.results
                    .iter()
                    .position(|&index| library.snippets()[index].id() == id)
            })
            .unwrap_or(0);
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Top);
    }

    pub(super) fn update_query(&mut self, library: &SnippetLibrary, cx: &gpui::App) {
        let field = self.search.read(cx);
        if !field.is_composing() && self.query != field.text() {
            self.query = field.text().to_owned();
            self.refresh(library, None);
        }
    }
}

impl ShelluneView {
    /// A sync or retry can reorder and replace the book. Resolve selections
    /// by stable id before replacing indices, including a suspended chooser.
    pub(in crate::app::view) fn reload_command_library(&mut self) {
        let mut next = SnippetLibrary::load(self.snippets.store().clone());
        if self.data_writes_held() {
            next.hold_writes();
        }
        let panel = &mut self.snippet_panel;
        let before = panel.results(&self.snippets);
        let selected = before
            .get(panel.selected())
            .map(|&index| self.snippets.snippets()[index].id());
        panel.keep();
        panel.expanded_filter = None;
        panel.reset_preview();
        let after = panel.results(&next);
        let cursor = selected
            .and_then(|id| {
                after
                    .iter()
                    .position(|&index| next.snippets()[index].id() == id)
            })
            .unwrap_or(0);
        panel.select(cursor, after.len());
        panel.scroll_to_selected();

        for picker in self.snippet_picker.iter_mut().chain(
            self.snippet_fill
                .iter_mut()
                .filter_map(|fill| fill.picker.as_mut()),
        ) {
            picker.refresh(&next, picker.selected_id(&self.snippets));
        }
        self.snippets = next;
    }

    fn reset_picker_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.snippet_picker.as_mut() {
            picker.search.update(cx, |field, cx| field.set_text("", cx));
            picker.update_query(&self.snippets, cx);
            window.focus(picker.search.read(cx).focus_handle());
            cx.notify();
        }
    }

    fn manage_picked_commands(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.snippet_picker.take() else {
            return;
        };
        self.open_snippets(false, cx);
        if let Some(search) = self.snippet_panel.search_field() {
            search.update(cx, |field, cx| field.set_text(&picker.query, cx));
        }
        self.snippet_panel.set_query(picker.query);
        self.snippet_panel
            .select(picker.cursor, picker.results.len());
        self.snippet_panel.scroll_to_selected();
        cx.notify();
    }

    fn snippet_picker_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = &event.keystroke.modifiers;
        let secondary = modifiers.number_of_modifiers() == 1 && modifiers.secondary();
        if !matches!(
            key,
            "escape" | "enter" | "up" | "down" | "pageup" | "pagedown"
        ) || (modifiers.modified() && !(secondary && key == "enter"))
        {
            return;
        }
        let row = self.metrics().scale(COMMAND_ROW_HEIGHT);
        let Some(picker) = self.snippet_picker.as_mut() else {
            return;
        };
        if picker.search.read(cx).is_composing() {
            return;
        }
        cx.stop_propagation();
        if key == "escape" {
            self.close_snippet_picker(cx);
            return;
        }
        picker.update_query(&self.snippets, cx);
        let count = picker.results.len();
        if count == 0 {
            return;
        }
        if key == "enter" {
            if !event.is_held
                && let Some(id) = picker.selected_id(&self.snippets)
            {
                self.pick_snippet(id, secondary, cx);
            }
            return;
        }
        let page = (picker.scroll.0.borrow().base_handle.bounds().size.height / row)
            .floor()
            .max(1.) as usize;
        let previous = picker.cursor;
        let next = match key {
            "up" => crate::app::palette::step(previous, -1, count),
            "down" => crate::app::palette::step(previous, 1, count),
            "pageup" => previous.saturating_sub(page),
            _ => (previous + page).min(count - 1),
        };
        picker.cursor = next;
        picker.scroll.scroll_to_item(
            next,
            if next > previous {
                ScrollStrategy::Bottom
            } else {
                ScrollStrategy::Top
            },
        );
        cx.notify();
    }

    fn picker_empty_state(&self, step: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let labels = copy::snippet_vars_for(self.workspace.locale());
        let ux = copy::ux_for(self.workspace.locale());
        let can_write = self.snippets.can_write();
        let empty = self.snippets.snippets().is_empty();
        let message = if !can_write {
            ux.snippet_unreadable_title
        } else if empty {
            labels.picker_empty
        } else {
            labels.picker_no_match
        };
        let action = if !can_write {
            Some(
                components::compact_button(labels.retry_read, Variant::Secondary, metrics)
                    .id("snippet.picker.retry")
                    .debug_selector(|| "snippet.picker.retry".to_owned())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if !view.snippets.can_write() {
                            view.reload_command_library();
                            if !view.snippets.can_write() {
                                view.toast(Tone::Warning, ux.snippet_unreadable_title, None, cx);
                            }
                        }
                        if let Some(picker) = &view.snippet_picker {
                            window.focus(picker.search.read(cx).focus_handle());
                        }
                        cx.notify();
                    })),
            )
        } else if !empty {
            Some(
                components::compact_button(labels.reset_all, Variant::Secondary, metrics)
                    .id("snippet.picker.reset")
                    .debug_selector(|| "snippet.picker.reset".to_owned())
                    .on_click(
                        cx.listener(|view, _, window, cx| view.reset_picker_query(window, cx)),
                    ),
            )
        } else if step {
            None
        } else {
            Some(
                components::compact_button(ux.snippet_new, Variant::Primary, metrics)
                    .id("snippet.picker.create")
                    .debug_selector(|| "snippet.picker.create".to_owned())
                    .on_click(cx.listener(|view, _, _, cx| view.open_snippets(true, cx))),
            )
        };
        div()
            .debug_selector(|| "snippet.picker.empty".to_owned())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(metrics.space(spacing::SNUG))
            .h(metrics.scale(COMMAND_ROW_HEIGHT * 2.5))
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(message)
            .children(action)
    }

    pub(in crate::app::view) fn snippet_picker_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        // A command can arrive with a query in the same update that created
        // the field, before the field observer has seen its first notification.
        self.snippet_picker
            .as_mut()?
            .update_query(&self.snippets, cx);
        let picker = self.snippet_picker.as_ref()?;
        let metrics = self.metrics();
        let labels = copy::snippet_vars_for(self.workspace.locale());
        let total = self.snippets.snippets().len();
        let count = picker.results.len();
        let (step, destination, unavailable) = match &picker.destination {
            PickerDestination::Step { index, .. } => (
                true,
                copy::fill(
                    labels.step_destination,
                    &[("count", &(index + 1).to_string())],
                ),
                false,
            ),
            PickerDestination::Terminal(target) => (
                false,
                self.command_destination(target.as_ref(), cx),
                self.command_unavailable(target.as_ref(), cx).is_some(),
            ),
        };
        let tally = div()
            .debug_selector(|| "snippet.picker.count".to_owned())
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(SharedString::from(if picker.query.trim().is_empty() {
                total.to_string()
            } else {
                format!("{count} / {total}")
            }));
        let (header, _) = self.modal_header_with_trailing(
            Some(if step { Icon::Layers } else { Icon::Play }),
            labels.picker_title.to_owned(),
            None,
            Some(tally.into_any_element()),
            "snippet.picker.close",
            cx,
            Self::close_snippet_picker,
        );
        let focused = picker.search.read(cx).focus_handle().is_focused(window);
        let search = div()
            .flex_none()
            .w_full()
            .min_w_0()
            .debug_selector(|| "snippet.picker.search".to_owned())
            .child(components::search_field(
                picker.search.clone().into_any_element(),
                None,
                None,
                if focused {
                    components::ControlState::Focused
                } else {
                    components::ControlState::Resting
                },
                metrics,
            ));
        let reserved = metrics.scale(RESERVED_HEIGHT);
        let height = window.viewport_size().height;
        let available =
            Self::command_list_height(metrics, total.clamp(3, VISIBLE_ROWS), height - reserved);
        let top = ((height - reserved - available) / 2.)
            .min(height * 0.25)
            .max(metrics.space(spacing::BASE));
        let list = if count == 0 {
            self.picker_empty_state(step, cx)
        } else {
            let results = picker.results.clone();
            let cursor = picker.cursor;
            let query = picker.query.clone();
            let list = uniform_list(
                "snippet.picker.list",
                count,
                cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|index| {
                            let snippet = view.snippets.snippets().get(results[index])?;
                            let id = snippet.id();
                            let source = results.clone();
                            Some(
                                view.command_result(snippet, index, index == cursor, true, &query)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(current) = &view.snippet_picker
                                            && std::rc::Rc::ptr_eq(&current.results, &source)
                                            && !current.search.read(cx).is_composing()
                                        {
                                            view.pick_snippet(id, false, cx);
                                        }
                                    })),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(picker.scroll.clone())
            .h_full()
            .w_full()
            .debug_selector(|| "snippet.picker.list".to_owned());
            div()
                .relative()
                .w_full()
                .h(available.min(metrics.scale(COMMAND_ROW_HEIGHT) * count))
                .flex_none()
                .child(list)
                .child(crate::app::scrollbar::for_list(
                    "snippet.picker.scrollbar",
                    &picker.scroll,
                ))
        };
        let destination = SharedString::from(destination);
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::SNUG))
            .child(
                div()
                    .id("snippet.picker.destination")
                    .debug_selector(|| "snippet.picker.destination".to_owned())
                    .tooltip(components::tooltip(destination.clone()))
                    .flex_none()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(if unavailable {
                        palette::WARNING
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .child(destination),
            )
            .child(search)
            .child(list)
            .into_any_element();
        let platform = crate::app::nav::Platform::current();
        let run_key = crate::app::keymap::keystroke_label(
            &format!("{}-enter", platform.keystroke_modifier()),
            platform,
        );
        let hint = |keys: SharedString, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        let footer = components::modal_footer(metrics)
            .debug_selector(|| "snippet.picker.footer".to_owned())
            .justify_start()
            .gap(metrics.space(spacing::BASE))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .when(count > 0, |bar| {
                bar.child(hint("↑↓".into(), self.strings().palette_key_move))
                    .when(!unavailable, |bar| {
                        bar.child(hint(
                            "↵".into(),
                            if step {
                                labels.fill_to_step
                            } else {
                                labels.fill_insert
                            },
                        ))
                        .when(!step, |bar| {
                            bar.child(hint(run_key.into(), labels.fill_run))
                        })
                    })
            })
            .when(count == 0 || unavailable, |bar| {
                bar.child(hint("Esc".into(), self.strings().palette_key_close))
            })
            .child(div().flex_1())
            .child(if step || (total == 0 && self.snippets.can_write()) {
                self.text_button(
                    "snippet.picker.cancel".into(),
                    labels.fill_cancel,
                    Variant::Ghost,
                    cx,
                    Self::close_snippet_picker,
                )
            } else {
                self.text_button(
                    "snippet.picker.manage".into(),
                    labels.picker_manage,
                    Variant::Ghost,
                    cx,
                    Self::manage_picked_commands,
                )
            });
        let dismiss = cx.listener(|view, _, _, cx| view.close_snippet_picker(cx));
        Some(
            self.modal_with(
                window,
                "snippet.picker",
                WIDTH,
                ModalContent {
                    header,
                    subtitle: None,
                    body,
                    footer: Some(footer),
                },
                ModalBehaviour {
                    top: Some(top),
                    dismiss: Some(Box::new(dismiss)),
                    ..Default::default()
                },
            )
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                view.snippet_picker_key(event, cx);
            })),
        )
    }
}
