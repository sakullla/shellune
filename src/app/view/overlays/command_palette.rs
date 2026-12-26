//! Command palette view. The keyboard and the scope buttons edit one field,
//! and all interaction refers to the same ranked snapshot.

use super::*;
use crate::app::copy::workbench_ux::workbench_ux_for;
use crate::app::palette::QueryMode;

impl ShelluneView {
    /// A scope change uses the same input path as typing its prefix, including
    /// resetting the scroll position and selection.
    pub(in crate::app) fn set_palette_search(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.palette.as_ref() else {
            return;
        };
        window.focus(field.read(cx).focus_handle());
        if !field.read(cx).is_composing() && field.read(cx).text() != query {
            field.update(cx, |field, cx| field.set_text(query, cx));
            self.sync_palette_search(cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn palette_field(&self) -> Option<&gpui::Entity<TextField>> {
        self.palette.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn palette_selection_bounds(&self) -> Option<gpui::Bounds<Pixels>> {
        let (_, query) = palette::parse_query(&self.palette_query);
        let index = rows(&self.palette_matches.entries, !query.trim().is_empty())
            .iter()
            .position(|row| *row == Row::Item(self.palette_selected))?;
        let mut bounds = self.palette_scroll.bounds_for_item(index)?;
        bounds.origin += self.palette_scroll.offset();
        Some(bounds)
    }

    pub(in crate::app::view) fn palette_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let field = self.palette.clone()?;
        self.modal_drawn.set(true);
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let width =
            px(components::PALETTE_WIDTH).min(viewport.width - metrics.space(spacing::LOOSE) * 2.0);
        let (mode, query) = palette::parse_query(&self.palette_query);
        let results = &self.palette_matches.entries;
        let selected = results.get(self.palette_selected);
        let panel = components::popover_surface()
            .id("palette")
            .debug_selector(|| "palette".to_owned())
            .absolute()
            .top(viewport.height * 0.12)
            .left((viewport.width - width) / 2.0)
            .w(width)
            .max_h(viewport.height * 0.88 - metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_xlarge())
            .flex()
            .flex_col()
            .overflow_hidden()
            .occlude()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.palette_key(event, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .h(metrics.scale(48.0))
                    .px(metrics.space(spacing::BASE))
                    .child(icons::icon(
                        Icon::Search,
                        metrics.icon_size(),
                        theme::swatch(colors::TEXT_SECONDARY),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "palette.field".to_owned())
                            .child(field),
                    ),
            )
            .child(self.palette_scopes(mode, cx))
            .child(components::form_rule())
            .child(self.palette_list(mode, !query.trim().is_empty(), cx))
            .child(crate::app::scrollbar::bar(
                "palette.scrollbar",
                self.palette_scroll.clone(),
            ))
            .child(self.palette_footer(selected));

        Some(
            super::super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("palette.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, window, cx| {
                                    this.close_palette(window, cx);
                                }),
                            ),
                    )
                    .child(theme::enter(panel, "palette.enter", theme::Enter::Settle)),
            ),
        )
    }

    fn palette_scopes(&self, mode: QueryMode, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let scopes = [
            (QueryMode::All, "palette.all", "", wb.palette_mode_all),
            (
                QueryMode::Connections,
                "palette.connections",
                "@",
                wb.palette_mode_connections,
            ),
            (
                QueryMode::Commands,
                "palette.commands",
                ">",
                wb.palette_mode_commands,
            ),
            (
                QueryMode::Library,
                "palette.library",
                "#",
                wb.palette_mode_library,
            ),
        ];
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .px(metrics.space(spacing::SNUG))
            .pb(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE))
            .text_size(metrics.caption_size());
        for (scope, id, prefix, label) in scopes {
            let active = scope == mode;
            let chip = div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .flex()
                .items_center()
                .justify_center()
                .h(metrics.compact_control_height())
                .gap(metrics.space(spacing::HAIRLINE + 1.0))
                .px(metrics.space(spacing::TIGHT + 2.0))
                .rounded(metrics.radius_medium())
                .cursor_pointer()
                .when(active, |el| {
                    el.text_color(theme::swatch(colors::ACCENT))
                        .bg(theme::swatch(colors::ACCENT_TINT))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |el| {
                    el.text_color(theme::swatch(colors::TEXT_SECONDARY))
                        .hover(|s| s.bg(theme::swatch(colors::SURFACE_HOVER)))
                })
                .when(!prefix.is_empty(), |el| {
                    el.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(active, |el| {
                                el.debug_selector(|| "palette.mode_chip".to_owned())
                            })
                            .child(prefix),
                    )
                })
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let query = scope.apply(&this.palette_query);
                    this.set_palette_search(query, window, cx);
                }));
            bar = bar.child(chip);
        }
        bar
    }

    fn palette_list(
        &self,
        mode: QueryMode,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let results = &self.palette_matches.entries;
        let drawn = rows(results, searching);
        let row_height = metrics.large_control_height() + metrics.space(2.0);
        let heading_height = metrics.compact_control_height() + metrics.space(2.0);
        let inset = metrics.space(spacing::TIGHT);
        // End the initial viewport on a full result, never part way through a
        // line or on a heading that belongs to the next page.
        const MAX_LIST_HEIGHT: f32 = 414.0;
        let mut content_height = px(0.0);
        let mut limit = px(0.0);
        for row in &drawn {
            content_height += match row {
                Row::Heading(_) => heading_height,
                Row::Item(_) => row_height,
            };
            if content_height > px(MAX_LIST_HEIGHT) {
                break;
            }
            if matches!(row, Row::Item(_)) {
                limit = content_height;
            }
        }

        let mut list = div()
            .id("palette.list")
            .debug_selector(|| "palette.list".to_owned())
            .flex()
            .flex_col()
            .max_h(limit.max(metrics.scale(144.0)) + inset * 2.0)
            .min_h_0()
            .flex_shrink()
            .overflow_y_scroll()
            .track_scroll(&self.palette_scroll)
            .p(inset);
        if results.is_empty() {
            return list.child(self.palette_empty(mode, cx));
        }
        let show_groups = searching && results.iter().any(|entry| entry.group != results[0].group);
        for row in drawn {
            list = match row {
                Row::Heading(group) => list.child(
                    components::section_label(
                        group_label(group, strings, self.workspace.locale()),
                        metrics,
                    )
                    .flex()
                    .items_center()
                    .h(heading_height)
                    .px(metrics.space(spacing::TIGHT)),
                ),
                Row::Item(index) => list.child(
                    self.palette_row(&results[index], index, searching, show_groups, cx)
                        .h(row_height),
                ),
            };
        }
        list
    }

    fn palette_empty(&self, mode: QueryMode, cx: &mut Context<Self>) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        let label = if mode == QueryMode::All {
            wb.palette_clear_query
        } else {
            wb.palette_scope_reset
        };
        div()
            .debug_selector(|| "palette.empty".to_owned())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(metrics.space(spacing::TIGHT))
            .h(metrics.scale(144.0))
            .text_size(metrics.label_size())
            .text_color(theme::swatch(colors::TEXT_SECONDARY))
            .child(self.strings().palette_empty)
            .child(
                components::compact_button(label, Variant::Secondary, metrics)
                    .id("palette.reset")
                    .debug_selector(|| "palette.reset".to_owned())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let query = if mode == QueryMode::All {
                            String::new()
                        } else {
                            QueryMode::All.apply(&this.palette_query)
                        };
                        this.set_palette_search(query, window, cx);
                    })),
            )
    }

    fn palette_footer(&self, selected: Option<&Entry>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let wb = workbench_ux_for(self.workspace.locale());
        let ux = copy::ux();
        let hint = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE + 1.0))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        let total = self.palette_matches.total;
        let shown = self.palette_matches.entries.len();
        let count = if total > shown {
            copy::fill(
                wb.palette_limited,
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            )
        } else if total == 1 {
            wb.palette_single.to_owned()
        } else {
            copy::fill(wb.palette_total, &[("count", &total.to_string())])
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::BASE))
            .h(metrics.large_control_height())
            .px(metrics.space(spacing::BASE))
            .border_t_1()
            .border_color(theme::swatch(colors::BORDER))
            .bg(theme::swatch(colors::CHROME))
            .rounded_b(metrics.radius_xlarge() - px(components::HAIRLINE_WIDTH))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(colors::TEXT_MUTED))
            .when(shown > 1, |bar| {
                bar.child(hint("↑↓", strings.palette_key_move))
            })
            .when_some(selected, |bar, entry| {
                let verb = match entry.command {
                    Command::Switch(_) => wb.palette_switch,
                    Command::Shell(_) => ux.new_terminal,
                    Command::Connect(_) | Command::QuickConnectDirect => strings.remote_connect,
                    Command::InsertSnippet(_) => ux.snippet_insert,
                    Command::PreviewBatchTemplate(_) => strings.import_preview,
                    Command::CycleTheme
                    | Command::ToggleSidebar
                    | Command::ToggleLanguage
                    | Command::ToggleFocusMode
                    | Command::ToggleMcpServer
                    | Command::TogglePaneZoom
                    | Command::ToggleBroadcast => wb.palette_switch,
                    Command::CycleTextSize
                    | Command::CycleMotion
                    | Command::ToggleFavorite(_)
                    | Command::StepTerminalFont(_, _)
                    | Command::ResetTerminalFont(_)
                    | Command::CycleTabAccent(_)
                    | Command::ClearTabAccent(_)
                    | Command::RestoreTabTitle(_) => wb.palette_confirm_action,
                    Command::CloseTab(_) => strings.palette_key_close,
                    _ => strings.palette_key_run,
                };
                bar.child(hint("↵", verb))
                    .when(matches!(entry.command, Command::InsertSnippet(_)), |bar| {
                        bar.child(hint("Shift ↵", ux.snippet_run))
                    })
            })
            .child(hint("Esc", strings.palette_key_close))
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "palette.count".to_owned())
                    .child(count),
            )
    }

    fn palette_row(
        &self,
        entry: &Entry,
        index: usize,
        searching: bool,
        show_groups: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let command = entry.command;
        let selected = self.palette_selected == index;
        let quick = command == Command::QuickConnectDirect;
        let show_detail = !quick
            && !entry.detail.trim().is_empty()
            && !entry.title.trim().eq_ignore_ascii_case(entry.detail.trim());
        let highlight = |text: &str| {
            let marks = if searching {
                palette::highlights(text, &self.palette_query)
            } else {
                Vec::new()
            };
            components::highlighted_text(text.to_owned(), marks)
        };
        let group = if quick {
            Some(workbench_ux_for(self.workspace.locale()).palette_quick_ssh)
        } else if show_groups {
            Some(group_label(entry.group, strings, self.workspace.locale()))
        } else {
            None
        };
        let tip = match command {
            Command::InsertSnippet(_) => Some(copy::fill(
                copy::ux().snippet_insert_action,
                &[("name", &entry.title)],
            )),
            Command::Connect(_) | Command::Switch(_) if show_detail => {
                Some(format!("{} · {}", entry.title, entry.detail))
            }
            _ if entry.title.chars().count() > 36 || quick => Some(entry.title.clone()),
            _ => None,
        };
        div()
            .id(("palette.item", index))
            .debug_selector(move || format!("palette.item.{index}"))
            .when_some(tip, |row, text| row.tooltip(components::tooltip(text)))
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::TIGHT + 2.0))
            .rounded(metrics.radius_medium())
            .cursor_pointer()
            .text_size(metrics.label_size())
            .when(selected, |row| row.bg(theme::swatch(colors::ACCENT_TINT)))
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    // GPUI can re-dispatch a move at the same physical location
                    // after a keyboard scroll. Keep the keyboard's choice then.
                    if this.palette_last_mouse != Some(event.position) {
                        this.palette_last_mouse = Some(event.position);
                        if this.palette_selected != index {
                            this.palette_selected = index;
                            cx.notify();
                        }
                    }
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_palette(command, window, cx);
            }))
            .child(
                icons::icon(
                    entry.icon,
                    metrics.icon_size(),
                    theme::swatch(if selected {
                        colors::ACCENT
                    } else {
                        colors::TEXT_MUTED
                    }),
                )
                .flex_none(),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_baseline()
                    .gap(metrics.space(spacing::TIGHT + 2.0))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .when(show_detail, |label| {
                                label.max_w(gpui::relative(0.56)).flex_none()
                            })
                            .truncate()
                            .text_color(theme::swatch(colors::TEXT_PRIMARY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(highlight(&entry.title)),
                    )
                    .when(show_detail, |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(colors::TEXT_MUTED))
                                .child(highlight(&entry.detail)),
                        )
                    }),
            )
            .when_some(
                match command {
                    Command::InsertSnippet(id) => Some(id),
                    _ => None,
                },
                |row, id| {
                    let ux = copy::ux();
                    let tip = format!(
                        "{} (Shift+Enter)",
                        copy::fill(ux.snippet_run_action, &[("name", &entry.title)])
                    );
                    row.child(
                        components::compact_button(ux.snippet_run, Variant::Ghost, metrics)
                            .id(("palette.snippet.run", index))
                            .debug_selector(move || format!("palette.snippet.run.{index}"))
                            .tooltip(components::tooltip(tip))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.run_palette(Command::RunSnippet(id), window, cx);
                            })),
                    )
                },
            )
            .when(entry.current, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::ACCENT))
                        .child(strings.palette_current),
                )
            })
            .when_some(group, |row, label| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_MUTED))
                        .child(label),
                )
            })
            .children(
                entry
                    .shortcut
                    .clone()
                    .map(|shortcut| components::kbd(shortcut, metrics)),
            )
    }
}
