//! Terminal find controls. Local history and the window-wide result list
//! share one field and keyboard order.

use super::*;

impl TerminalPane {
    pub(super) fn search_bar(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let ux = crate::app::copy::ux_for(self.locale);
        let focused = self.search_focused;
        // The query field is the keyboard's part only until Tab moves on; its ring
        // and caret follow the part, not the bar (ADR-6).
        let query_active = focused && self.search_part == SearchPart::Query;
        // The part Tab put the keyboard on is drawn with the focus ring, so the
        // walk is visible on the control itself rather than only in the order (ADR-6).
        let part_ring = |part: SearchPart| -> Vec<BoxShadow> {
            if self.search_focused && self.search_part == part {
                vec![BoxShadow {
                    color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.55).into(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(SEARCH_FOCUS_HALO),
                }]
            } else {
                Vec::new()
            }
        };
        let inline_marked = if self.search_captures_keyboard() {
            self.marked.as_deref().filter(|text| !text.is_empty())
        } else {
            None
        };
        let empty_query = self.search_query.is_empty() && inline_marked.is_none();
        let labels = crate::app::copy::workbench_ux::workbench_ux_for(self.locale);
        let window_scope = self.window_search.is_some();
        let search_note = self.search_note();
        // Keep the arrows next to the field as the count changes. Longer
        // messages use the space normally occupied by the keyboard hint.
        let position = match &search_note {
            SearchNote::Position { position, total }
            | SearchNote::Updating { position, total }
            | SearchNote::Evicted { position, total }
                if *total > 0 =>
            {
                Some(format!("{position} / {total}"))
            }
            _ => None,
        };
        let count = div()
            .min_w(metrics.scale(SEARCH_COUNT_WIDTH))
            .flex_none()
            .text_center()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
            .when_some(position, |note, count| {
                note.debug_selector(|| "terminal.search.position".to_owned())
                    .child(SharedString::from(count))
            });
        let secondary = theme::swatch(shell_palette::TEXT_SECONDARY);
        let message = div()
            .min_w(metrics.scale(SEARCH_HINT_MIN_WIDTH))
            .flex_1()
            .text_size(metrics.caption_size())
            .text_color(secondary);
        let mut error = None;
        let status = match search_note {
            SearchNote::Empty => message
                .debug_selector(|| "terminal.search.empty".to_owned())
                .child(if window_scope {
                    labels.find_no_results
                } else {
                    strings.terminal_search_empty
                }),
            SearchNote::Updating { .. } => message
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HALF))
                .debug_selector(|| "terminal.search.updating".to_owned())
                .child(components::loading_indicator(metrics))
                .child(strings.terminal_search_updating),
            SearchNote::Stale => message
                .debug_selector(|| "terminal.window.stale".to_owned())
                .text_color(Tone::Warning.text())
                .child(labels.find_stale),
            SearchNote::Evicted { .. } => message
                .debug_selector(|| "terminal.search.evicted".to_owned())
                .text_color(Tone::Warning.text())
                .child(strings.terminal_search_evicted),
            SearchNote::Invalid(reason) => {
                error = Some(
                    div()
                        .flex_none()
                        .w_full()
                        .debug_selector(|| "terminal.search.error".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .child(SharedString::from(format!(
                            "{}: {reason}",
                            strings.terminal_search_invalid
                        ))),
                );
                div().flex_1()
            }
            SearchNote::Silent | SearchNote::Position { .. } => {
                let hint = if !focused {
                    strings.terminal_search_keyboard_terminal
                } else if window_scope {
                    labels.find_window_keys
                } else {
                    strings.terminal_search_keys
                };
                message
                    .truncate()
                    .debug_selector(move || {
                        if focused {
                            "terminal.search.keys".to_owned()
                        } else {
                            "terminal.search.keys.terminal".to_owned()
                        }
                    })
                    .when(focused, |hint| {
                        hint.text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    })
                    .child(hint)
            }
        };
        let accent = theme::swatch(shell_palette::ACCENT);
        let query_text_floor =
            components::reserved_text_width(strings.terminal_search, metrics.caption_size());
        let query_content = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w(if empty_query {
                query_text_floor
            } else {
                px(0.0)
            })
            .overflow_hidden()
            .debug_selector(|| "terminal.search.query".to_owned())
            .font_family(monospace_family())
            .text_size(metrics.caption_size())
            .child(div().flex_1().min_w_0().child(self.search_field.clone()))
            .when_some(inline_marked, |row, marked| {
                row.child(
                    div()
                        .flex_none()
                        .px(px(spacing::HALF))
                        .bg(theme::swatch_over(
                            shell_palette::SURFACE_SELECTED,
                            shell_palette::SURFACE,
                        ))
                        .border_b_1()
                        .border_color(accent)
                        .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                        .debug_selector(|| "terminal.search.composition".to_owned())
                        .child(SharedString::from(marked.to_owned())),
                )
            });
        let has_query_to_clear = !self.search_query.is_empty();
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::NARROW))
            .debug_selector(|| "terminal.search.bar".to_owned())
            .on_action(cx.listener(|this, _: &TerminalSearch, window, cx| {
                if !this.can_search() {
                    cx.propagate();
                    return;
                }
                this.toggle_search(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalCopy, window, cx| {
                if this.copy_selection_from_key(window, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &TerminalPaste, window, cx| {
                if cx.read_from_clipboard().is_none() {
                    cx.propagate();
                    return;
                }
                this.paste(window, cx);
                cx.stop_propagation();
            }))
            // The field the keys are going to says so, and says it twice: an accent
            // border with a soft ring while the bar holds the keyboard, a neutral one
            // once the terminal has it back, and the hint beside it names where the
            // keys go in words as well (R4).
            .child(
                div()
                    .id("terminal.search.field")
                    .flex()
                    .items_center()
                    .cursor_text()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let keystroke = &event.keystroke;
                        let modifiers = &keystroke.modifiers;
                        let key = keystroke.key.as_str();
                        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
                        let ctrl_only = modifiers.control && !modifiers.alt && !modifiers.platform;
                        let mac = crate::app::nav::Platform::current()
                            == crate::app::nav::Platform::MacOs;
                        let bar_alt =
                            modifiers.alt && !modifiers.platform && (!modifiers.control || mac);
                        let secondary_only = ((modifiers.control && !modifiers.platform)
                            || (modifiers.platform && !modifiers.control))
                            && !modifiers.alt;
                        if this.marked.is_some() || this.search_field.read(cx).is_composing() {
                            return;
                        }
                        if key == "escape" && plain {
                            this.close_search(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "pageup" | "pagedown")
                            && plain
                            && this.window_search.is_some()
                        {
                            this.page_window_results(key == "pagedown", cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "enter" && plain && modifiers.shift {
                            this.previous_search_hit(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "up" | "down") && plain && this.window_search.is_some() {
                            this.step_window_result(if key == "up" { -1 } else { 1 }, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "up" | "down") && plain && this.window_search.is_none() {
                            this.step_search_history(key == "up", cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "k" && ctrl_only && !modifiers.shift {
                            this.search_field_kill_to_end(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "u" && ctrl_only && !modifiers.shift {
                            this.search_field_kill_to_start(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "e" && ctrl_only && !modifiers.shift {
                            this.search_field_move_to_end(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "backspace" | "w") && ctrl_only && !modifiers.shift {
                            this.search_field_delete_word_backward(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "left" | "right") && ctrl_only {
                            this.search_field_move_word(
                                key == "right",
                                modifiers.shift,
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                            return;
                        }
                        if key == "a" && mac && ctrl_only && !modifiers.shift {
                            this.search_field_select_all(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "c" && bar_alt && !modifiers.shift {
                            this.toggle_case_sensitive(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "r" && bar_alt && !modifiers.shift {
                            this.toggle_regex(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "w" && bar_alt && !modifiers.shift {
                            this.toggle_window_search(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "b" && bar_alt && !modifiers.shift {
                            this.toggle_whole_word(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "s" && bar_alt && !modifiers.shift {
                            this.toggle_in_selection(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "l" && bar_alt && !modifiers.shift {
                            this.toggle_wrap(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "c"
                            && secondary_only
                            && !modifiers.shift
                            && !this.search_field.read(cx).has_selection()
                        {
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "up" | "down" | "pageup" | "pagedown")
                            || (key == "l" && ctrl_only && !modifiers.shift)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.search_seed_selected = false;
                            this.focus_search_query(window, cx);
                            cx.notify();
                        }),
                    )
                    .w(gpui::relative(0.34))
                    .flex_none()
                    .h(metrics.hit_target())
                    .min_w(metrics.scale(SEARCH_QUERY_MIN_WIDTH))
                    .max_w(metrics.scale(SEARCH_FIELD_MAX_WIDTH))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(shell_palette::SURFACE))
                    .border_1()
                    .border_color(if query_active {
                        accent
                    } else {
                        theme::swatch(shell_palette::BORDER_STRONG)
                    })
                    .when(query_active, |field| {
                        field.shadow(vec![BoxShadow {
                            color: theme::faded(accent, 0.22).into(),
                            offset: point(px(0.0), px(0.0)),
                            blur_radius: px(0.0),
                            spread_radius: px(SEARCH_FOCUS_HALO),
                        }])
                    })
                    .pl(metrics.space(spacing::TIGHT))
                    .gap(metrics.space(spacing::NARROW))
                    .pr(if has_query_to_clear {
                        px(0.0)
                    } else {
                        metrics.scale(spacing::HAIRLINE)
                    })
                    .debug_selector(move || {
                        if focused {
                            "terminal.search.keyboard.bar".to_owned()
                        } else {
                            "terminal.search.keyboard.terminal".to_owned()
                        }
                    })
                    .child(crate::app::icons::icon(
                        Icon::Search,
                        metrics.small_icon_size(),
                        if query_active { accent } else { secondary },
                    ))
                    .child(query_content)
                    .when(has_query_to_clear, |field| {
                        field.child(
                            components::icon_only_button(Icon::Close, metrics)
                                .size(metrics.hit_target())
                                .shadow(part_ring(SearchPart::Clear))
                                .id("terminal.search.clear")
                                .debug_selector(|| "terminal.search.clear".to_owned())
                                .tooltip(components::tooltip(ux.field_clear))
                                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.clear_search_query(window, cx);
                                })),
                        )
                    }),
            );
        let with_key =
            |label: &'static str, key: &'static str| SharedString::from(format!("{label} ({key})"));
        // Two arrows, then the switches, then the hint, then the close: the arrows are the
        // verbs of a search, so they stand next to the count they move.
        bar = bar.child(count).child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(
                    components::icon_only_button(Icon::ChevronUp, metrics)
                        .shadow(part_ring(SearchPart::Previous))
                        .id("terminal.search.previous")
                        .debug_selector(|| "terminal.search.previous".to_owned())
                        .tooltip(components::tooltip(with_key(
                            strings.terminal_search_previous,
                            if self.window_search.is_some() {
                                "↑"
                            } else {
                                "Shift+Enter"
                            },
                        )))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.previous_search_hit(cx);
                        })),
                )
                .child(
                    components::icon_only_button(Icon::ChevronDown, metrics)
                        .shadow(part_ring(SearchPart::Next))
                        .id("terminal.search.next")
                        .debug_selector(|| "terminal.search.next".to_owned())
                        .tooltip(components::tooltip(with_key(
                            strings.terminal_search_next,
                            if self.window_search.is_some() {
                                "↓"
                            } else {
                                "Enter"
                            },
                        )))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.next_search_hit(cx);
                        })),
                ),
        );
        bar.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(
                    Self::search_switch(
                        "Aa",
                        with_key(strings.terminal_search_case, "Alt+C"),
                        self.search_options.case_sensitive,
                        metrics,
                        "terminal.search.case",
                        Self::toggle_case_sensitive,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Case)),
                )
                .child(
                    Self::search_switch(
                        ".*",
                        with_key(strings.terminal_search_regex, "Alt+R"),
                        self.search_options.regex,
                        metrics,
                        "terminal.search.regex",
                        Self::toggle_regex,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Regex)),
                )
                .child(
                    Self::search_switch(
                        "W",
                        with_key(strings.terminal_search_whole_word, "Alt+B"),
                        self.search_options.whole_word,
                        metrics,
                        "terminal.search.whole_word",
                        Self::toggle_whole_word,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::WholeWord)),
                )
                .child(
                    Self::search_switch(
                        "S",
                        with_key(strings.terminal_search_selection, "Alt+S"),
                        self.search_options.in_selection,
                        metrics,
                        "terminal.search.selection",
                        Self::toggle_in_selection,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Selection)),
                )
                .child(
                    Self::search_switch(
                        "↻",
                        with_key(strings.terminal_search_wrap, "Alt+L"),
                        self.search_options.wrap,
                        metrics,
                        "terminal.search.wrap",
                        Self::toggle_wrap,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Wrap)),
                ),
        )
        .child(
            components::segmented(metrics)
                .shadow(part_ring(SearchPart::Window))
                .child(
                    components::segment(labels.find_pane, !window_scope, metrics)
                        .id("terminal.search.pane")
                        .debug_selector(|| "terminal.search.pane".into())
                        .tooltip(components::tooltip(with_key(labels.find_scope, "Alt+W")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.window_search.is_some() {
                                this.toggle_window_search(window, cx);
                            } else {
                                this.focus_search_query(window, cx);
                            }
                        })),
                )
                .child(
                    components::segment(labels.find_window, window_scope, metrics)
                        .id("terminal.search.window")
                        .debug_selector(|| "terminal.search.window".into())
                        .tooltip(components::tooltip(with_key(labels.find_scope, "Alt+W")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.window_search.is_none() {
                                this.toggle_window_search(window, cx);
                            } else {
                                this.focus_search_query(window, cx);
                            }
                        })),
                ),
        )
        .when(window_scope && has_query_to_clear, |bar| {
            bar.child(
                components::icon_only_button(Icon::Refresh, metrics)
                    .shadow(part_ring(SearchPart::Refresh))
                    .id("terminal.search.refresh")
                    .debug_selector(|| "terminal.search.refresh".to_owned())
                    .tooltip(components::tooltip(labels.find_refresh))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.refresh_window_results(window, cx);
                    })),
            )
        })
        .child(status)
        .child(
            components::icon_only_button(Icon::Close, metrics)
                .shadow(part_ring(SearchPart::Close))
                .id("terminal.search.close")
                .debug_selector(|| "terminal.search.close".to_owned())
                .tooltip(components::tooltip(with_key(
                    strings.terminal_search_close,
                    "Esc",
                )))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_search(window, cx);
                })),
        )
        .children(error)
    }

    /// One switch of the find bar.
    ///
    /// A square the size of its neighbours holding a short glyph (`Aa`, `.*`), as in an
    /// editor's find widget. Off it is quiet; on it sits on the accent tint with a thin
    /// accent edge, so the state is read from the control itself and not from colour
    /// alone. The full name and the key are in the tooltip (R3, R13). The identifier is
    /// also the debug selector, so a test clicks the same control a person does.
    fn search_switch(
        glyph: &'static str,
        tooltip: SharedString,
        on: bool,
        metrics: Metrics,
        id: &'static str,
        toggle: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let on_bg = theme::swatch(shell_palette::ACCENT_TINT);
        let on_hover = theme::swatch_over(shell_palette::SURFACE_HOVER, shell_palette::ACCENT_TINT);
        let on_border = theme::swatch(shell_palette::ACCENT);
        let on_text = theme::swatch(shell_palette::ACCENT_ON_TINT);
        let off_hover = theme::swatch_over(shell_palette::SURFACE_HOVER, shell_palette::CHROME);
        let off_text = theme::swatch(shell_palette::TEXT_SECONDARY);
        let off_hover_text = theme::swatch(shell_palette::TEXT_PRIMARY);
        let size = metrics.hit_target();
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .min_w(size)
            .h(size)
            .px(metrics.scale(spacing::NARROW))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .font_family(monospace_family())
            .text_size(metrics.caption_size())
            .cursor_pointer()
            .when(on, |pill| {
                pill.bg(on_bg)
                    .border_color(on_border)
                    .text_color(on_text)
                    .font_weight(FontWeight::MEDIUM)
                    .hover(move |style| style.bg(on_hover))
            })
            .when(!on, |pill| {
                pill.border_color(theme::clear())
                    .text_color(off_text)
                    .hover(move |style| style.bg(off_hover).text_color(off_hover_text))
            })
            .child(
                div()
                    .debug_selector(move || format!("{id}.{}", if on { "on" } else { "off" }))
                    .child(glyph),
            )
            .tooltip(components::tooltip(tooltip))
            .on_click(cx.listener(move |this, _event, _window, cx| toggle(this, cx)))
    }
}
