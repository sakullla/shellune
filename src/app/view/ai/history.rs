//! Saved conversations. Search results are independent of the open transcript,
//! so browsing them never switches a draft or stops a running reply.

use super::*;

impl ShelluneView {
    fn reset_history_position(&mut self) {
        self.ai_panel.sidebar_cursor = None;
        self.ai_panel
            .sidebar_scroll
            .set_offset(gpui::Point::default());
    }

    /// Streaming, caret blinks and hover redraw this panel frequently. Scan the
    /// saved messages once per search or successful history change, retaining
    /// just the first matching message number for each conversation.
    fn refresh_history_matches(&mut self, query: &str) {
        let revision = self.ai_history.revision();
        if self.ai_panel.sidebar_query == query {
            if self.ai_panel.sidebar_revision == revision {
                return;
            }
        } else {
            self.reset_history_position();
            query.clone_into(&mut self.ai_panel.sidebar_query);
        }
        self.ai_panel.sidebar_matches.clear();
        self.ai_panel.sidebar_revision = revision;
        if query.is_empty() {
            return;
        }
        for thread in self.ai_history.conversations() {
            if let Some(position) = thread
                .messages
                .iter()
                .position(|message| contains_ascii_case_insensitive(&message.content, query))
            {
                self.ai_panel
                    .sidebar_matches
                    .insert(thread.id.clone(), position);
            }
        }
    }

    pub(crate) fn history_search_field(&mut self, cx: &mut Context<Self>) -> Entity<TextField> {
        let placeholder = copy::ai_for(self.workspace.locale()).sidebar_search_short;
        if let Some(field) = self.ai_panel.sidebar_search.as_ref() {
            field.update(cx, |field, cx| field.set_placeholder(placeholder, cx));
            return field.clone();
        }
        let parent = cx.entity().downgrade();
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_clearable(true, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_bubbles_vertical_arrows(true);
            field.on_submit(move |text, _, app| {
                let _ = parent.update(app, |this, cx| {
                    let query = text.trim();
                    this.refresh_history_matches(&query.to_ascii_lowercase());
                    let threads = this.ai_sidebar_threads(
                        &this.ai_panel.sidebar_query,
                        this.ai_panel.sidebar_scope,
                    );
                    let cursor = this.ai_panel.sidebar_cursor.as_deref();
                    let target = threads
                        .iter()
                        .find(|conv| Some(conv.id.as_str()) == cursor)
                        .or_else(|| threads.first())
                        .map(|conv| conv.id.clone());
                    if let Some(id) = target {
                        this.open_history_match(&id, query, cx);
                    }
                });
                // Keep the search intact when opening a result.
                false
            });
            field
        });
        cx.observe(&field, |this, field, cx| {
            let query = field.read(cx).text().trim().to_ascii_lowercase();
            this.refresh_history_matches(&query);
            cx.notify();
        })
        .detach();
        self.ai_panel.sidebar_search = Some(field.clone());
        field
    }

    /// Selecting a body match reveals it in the existing transcript finder.
    /// Matching a host name or a custom title alone leaves the latest reply in view.
    fn open_history_match(&mut self, id: &str, query: &str, cx: &mut Context<Self>) {
        let Some(conv) = self.ai_history.get(id) else {
            return;
        };
        let find = !query.is_empty()
            && self.ai_panel.sidebar_matches.contains_key(id)
            && conv
                .messages
                .iter()
                .any(|message| ai_find_count(message, query) != 0);
        self.ai_panel.sidebar_drawer_open = false;
        self.ai_panel.sidebar_cursor = None;
        if self.ai_panel.in_chat_find_open {
            self.ai_close_in_chat_find(cx);
        }
        self.ai_select_thread(id.to_owned(), cx);
        if find {
            self.focus_ai_prompt_pending = false;
            self.ai_open_in_chat_find(cx);
            if let Some(field) = self.ai_panel.in_chat_find.as_ref() {
                field.update(cx, |field, cx| field.set_text(query, cx));
            }
            self.ai_panel.in_chat_find_active = 0;
            self.ai_panel.in_chat_find_reveal = true;
        } else {
            self.focus_ai_prompt_pending = true;
        }
        cx.notify();
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_history_results(
        &mut self,
        query: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let field = self.history_search_field(cx);
        field.update(cx, |field, cx| field.set_text(query, cx));
        self.refresh_history_matches(&query.to_ascii_lowercase());
        if self.ai_panel.sidebar_matches.is_empty() {
            return Err("no fixture messages match the history search".into());
        }
        self.focus_ai_prompt_pending = false;
        self.ai_inline_focus_pending = Some(field.read(cx).focus_handle().clone());
        cx.notify();
        Ok(())
    }

    fn history_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.ai_panel.sidebar_search.as_ref() else {
            return;
        };
        if !field.read(cx).focus_handle().is_focused(window) || event.keystroke.modifiers.modified()
        {
            return;
        }
        let down = match event.keystroke.key.as_str() {
            "up" => false,
            "down" => true,
            _ => return,
        };
        cx.stop_propagation();
        let threads =
            self.ai_sidebar_threads(&self.ai_panel.sidebar_query, self.ai_panel.sidebar_scope);
        if threads.is_empty() {
            return;
        }
        let current = self
            .ai_panel
            .sidebar_cursor
            .as_deref()
            .and_then(|cursor| threads.iter().position(|thread| thread.id == cursor));
        let last = threads.len() - 1;
        let next = match (current, down) {
            (Some(row), true) => (row + 1).min(last),
            (Some(row), false) => row.saturating_sub(1),
            (None, true) => 0,
            (None, false) => last,
        };
        let updated = threads
            .iter()
            .map(|conv| conv.updated_unix)
            .collect::<Vec<_>>();
        let today = copy::ai_ux::local_day_number(now_unix());
        let headings = ai_history_sections(&updated, today, copy::ai_ux::local_day_number)
            .iter()
            .take_while(|(_, rows)| rows.start <= next)
            .count();
        self.ai_panel.sidebar_cursor = Some(threads[next].id.clone());
        self.ai_panel.sidebar_scroll.scroll_to_item(next + headings);
        cx.notify();
    }

    /// The row's menu button. `stop` makes it a tab stop: only the open conversation and
    /// the one under the keyboard's cursor have one, so Tab does not walk the whole list.
    fn history_actions(&self, id: &str, index: usize, stop: bool, cx: &mut Context<Self>) -> Div {
        let strings = copy::ai_for(self.workspace.locale());
        let metrics = self.metrics();
        let id = id.to_owned();
        let active = self.picker_is_open(PickerKind::AiHistoryActions)
            && self.ai_panel.sidebar_menu_target.as_ref() == Some(&id);
        let menu = if active {
            let target = id.clone();
            self.picker_popover(
                PickerKind::AiHistoryActions,
                vec![
                    PickerItem::new("ai.sidebar.rename", strings.rename_thread).icon(Icon::Pencil),
                    PickerItem::new("ai.sidebar.delete", strings.delete_thread)
                        .icon(Icon::Trash)
                        .enabled(!self.history_change_busy(&id)),
                ],
                move |this, choice, _, cx| {
                    // A background reply may have reordered the visible list.
                    if this.ai_history.get(&target).is_none()
                        || (choice != 0 && this.history_change_busy(&target))
                    {
                        return;
                    }
                    this.ai_panel.sidebar_drawer_open = false;
                    this.ai_select_thread(target.clone(), cx);
                    if choice == 0 {
                        this.ai_start_rename_thread(cx);
                    } else {
                        this.ask_history_question(AiHistoryAction::Delete, cx);
                    }
                },
                cx,
            )
        } else {
            None
        };
        div()
            .relative()
            .flex_none()
            .child({
                let button = components::toggle_icon_button(Icon::More, active, metrics)
                    .id(("ai.sidebar.actions", index))
                    .debug_selector(move || format!("ai.sidebar.item.{index}.more"))
                    .tooltip(components::tooltip(strings.conversation_actions));
                let open = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.ai_panel.sidebar_menu_target = Some(id.clone());
                    this.toggle_picker(PickerKind::AiHistoryActions, 2, window, cx);
                };
                if stop {
                    self.panel_menu_stop(button, open, cx)
                } else {
                    // Like a stop, a press leaves the keyboard where it was.
                    button
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            open(this, window, cx);
                        }))
                }
            })
            .children(menu)
    }

    fn history_row(
        &self,
        conv: &shellune_storage::AiConversation,
        index: usize,
        active: bool,
        query: &SharedString,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let id = conv.id.clone();
        let cursor = self.ai_panel.sidebar_cursor.as_ref() == Some(&id);
        let title = conv
            .display_title()
            .unwrap_or_else(|| strings.new_chat.to_owned());
        let scope = self.ai_scope_display_label(conv.effective_scope());
        let age =
            (conv.updated_unix != 0).then(|| copy::relative_time(conv.updated_unix, now, locale));
        let count = if conv.messages.len() == 1 {
            ux.history_one_message.to_owned()
        } else {
            copy::fill_count(strings.thread_message_count, conv.messages.len())
        };
        let tooltip = format!("{title}\n{scope} · {count}");
        let title_matches = find_matches_in_text(&title, query);
        let scope_matches = find_matches_in_text(&scope, query);
        let match_line = self
            .ai_panel
            .sidebar_matches
            .get(&id)
            .filter(|_| !query.is_empty() && title_matches.is_empty() && scope_matches.is_empty())
            .map(|position| {
                copy::fill(
                    ux.history_body_match,
                    &[("index", &(position + 1).to_string())],
                )
            });
        let streaming = self.ai_panel.is_streaming_conversation(&id);
        let needs_approval = self.ai_panel.streams.get(&id).is_some_and(|stream| {
            stream.current_approval.is_some() || stream.current_multi_file_approval.is_some()
        });
        let mut meta = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(move || format!("ai.sidebar.item.{index}.meta"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(components::highlighted_text(
                        SharedString::from(scope),
                        scope_matches,
                    )),
            );
        if needs_approval || streaming {
            let (label, ink) = if needs_approval {
                (ux.history_ask, palette::WARNING)
            } else {
                (ux.history_sending, palette::ACCENT)
            };
            meta = meta.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HALF))
                    .text_color(theme::swatch(ink))
                    .debug_selector(move || format!("ai.sidebar.item.{index}.streaming"))
                    .child(
                        div()
                            .flex_none()
                            .size(metrics.scale(AI_STREAM_DOT_SIZE))
                            .rounded_full()
                            .bg(theme::swatch(ink)),
                    )
                    .child(label),
            );
        } else if let Some(line) = match_line {
            meta = meta.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HALF))
                    .text_color(theme::swatch(palette::ACCENT))
                    .debug_selector(move || format!("ai.sidebar.item.{index}.match"))
                    .child(icons::icon(
                        Icon::Search,
                        metrics.small_icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(line),
            );
        } else if let Some(time) = age {
            meta = meta.child(div().flex_none().child(time));
        }
        let menu_open = self.picker_is_open(PickerKind::AiHistoryActions)
            && self.ai_panel.sidebar_menu_target.as_ref() == Some(&id);
        let attention = components::Attention {
            selected: active,
            cursor,
            menu_open,
        };
        let actions = components::RevealedActions::new(
            format!("ai.sidebar.item.{id}.actions"),
            components::ROW_GROUP,
            attention,
            self.history_actions(&id, index, attention.holds(), cx),
        );
        let state = if active {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        let query = query.clone();
        let menu_id = id.clone();
        components::list_row_frame(state, metrics)
            .id(SharedString::from(format!("ai.sidebar.item.{id}")))
            .debug_selector(move || format!("ai.sidebar.item.{index}"))
            .flex_col()
            .items_start()
            .gap(metrics.space(spacing::HAIRLINE))
            .cursor_pointer()
            .when(cursor, |row| {
                row.border_color(theme::swatch(palette::FOCUS_RING))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.ai_panel.sidebar_menu_target = Some(menu_id.clone());
                    this.toggle_picker(PickerKind::AiHistoryActions, 2, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_history_match(&id, &query, cx);
            }))
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .id(("ai.sidebar.title", index))
                    .debug_selector(move || format!("ai.sidebar.item.{index}.title"))
                    .tooltip(components::tooltip(tooltip))
                    .whitespace_normal()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(metrics.label_size())
                    .line_height(relative(1.4))
                    .font_weight(if active {
                        metrics.medium_weight()
                    } else {
                        metrics.body_weight()
                    })
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(components::highlighted_text(
                        SharedString::from(title),
                        title_matches,
                    )),
            )
            .child(meta.child(actions))
    }

    pub(super) fn ai_fullscreen_sidebar(&mut self, as_drawer: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let active_conv_id = self.ai_conversation_id();
        let search_field = self.history_search_field(cx);
        let raw_query = SharedString::from(search_field.read(cx).text().trim().to_owned());
        let query = raw_query.to_ascii_lowercase();
        self.refresh_history_matches(&query);
        let scope_filter = self.ai_panel.sidebar_scope;
        let threads = self.ai_sidebar_threads(&query, scope_filter);
        let count = threads.len();
        let searching = !query.is_empty();

        let new_hover_border = theme::faded(theme::swatch(palette::ACCENT), 0.5);
        let new_chat_button = div()
            .id("ai.sidebar.new")
            .debug_selector(|| "ai.sidebar.new".to_owned())
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .justify_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .h(metrics.control_height())
            .px(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::ACCENT_TINT))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.25))
            .text_size(metrics.label_size())
            .font_weight(metrics.medium_weight())
            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            .cursor_pointer()
            .hover(move |style| style.border_color(new_hover_border))
            .tooltip(components::tooltip(strings.new_conversation))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let _ = this.ai_new_thread(cx);
                if as_drawer {
                    this.ai_panel.sidebar_drawer_open = false;
                }
            }))
            .child(
                icons::icon(
                    Icon::Plus,
                    metrics.small_icon_size(),
                    theme::swatch(palette::ACCENT_ON_TINT),
                )
                .flex_none(),
            )
            .child(div().min_w_0().truncate().child(strings.new_conversation));

        let collapse_button = components::icon_only_button(Icon::Sidebar, metrics)
            .flex_none()
            .id("ai.fullscreen.sidebar.toggle")
            .debug_selector(|| "ai.fullscreen.sidebar.toggle".to_owned())
            .tooltip(components::tooltip(strings.sidebar_collapse))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if as_drawer {
                    this.ai_panel.sidebar_drawer_open = false;
                } else {
                    this.ai_panel.sidebar_open = false;
                }
                cx.notify();
            }));

        let hover_seg_text = theme::swatch(palette::TEXT_PRIMARY);
        let mut scope_pills = components::segmented(metrics)
            .w_full()
            .flex_nowrap()
            .debug_selector(|| "ai.sidebar.scopes".to_owned());
        let ux = copy::ai_ux::ai_ux_for(locale);
        // Each filter says what it holds, since "Temp" and "Global" are not
        // self-explanatory (R12).
        for (filter, label, hint, sel) in [
            (
                AiScopeFilter::All,
                strings.scope_all,
                ux.scope_all_hint,
                "ai.sidebar.scope.all",
            ),
            (
                AiScopeFilter::Global,
                strings.scope_global,
                ux.scope_global_hint,
                "ai.sidebar.scope.global",
            ),
            (
                AiScopeFilter::Hosts,
                strings.scope_hosts,
                ux.scope_hosts_hint,
                "ai.sidebar.scope.hosts",
            ),
            (
                AiScopeFilter::Sessions,
                strings.scope_sessions_short,
                ux.scope_sessions_hint,
                "ai.sidebar.scope.sessions",
            ),
        ] {
            let active = scope_filter == filter;
            let seg = div()
                .id(sel)
                .debug_selector(move || sel.to_owned())
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .h(metrics.compact_control_height())
                .px(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.ai_panel.sidebar_scope = filter;
                    this.reset_history_position();
                    cx.notify();
                }))
                .child(div().min_w_0().truncate().child(label));
            let seg = if active {
                seg.bg(theme::swatch(palette::SEGMENT_THUMB))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .font_weight(metrics.medium_weight())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
                    .elevation(Elevation::Raised)
            } else {
                seg.text_color(theme::swatch(palette::TEXT_MUTED))
                    .border_1()
                    .border_color(theme::clear())
                    .hover(move |style| style.text_color(hover_seg_text))
            };
            scope_pills = scope_pills.child(seg);
        }

        let now = now_unix();
        let mut list = div()
            .id("ai.sidebar.list")
            .debug_selector(|| "ai.sidebar.list".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .pr(crate::app::scrollbar::track_width(metrics))
            .track_scroll(&self.ai_panel.sidebar_scroll)
            .gap(metrics.scale(spacing::HALF));

        if threads.is_empty() {
            let scoped = scope_filter != AiScopeFilter::All;
            let message = if searching {
                strings.sidebar_empty_search
            } else if scoped {
                ux.history_in_scope
            } else {
                strings.sidebar_empty
            };
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "ai.sidebar.empty".to_owned())
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::LOOSE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(
                        div()
                            .min_w_0()
                            .w_full()
                            .whitespace_normal()
                            .font_weight(metrics.medium_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(message),
                    )
                    .when(!searching && !scoped, |empty| {
                        empty.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .child(ux.sidebar_empty_hint),
                        )
                    })
                    .when(searching || scoped, |empty| {
                        empty.child(
                            components::compact_button(
                                if searching {
                                    ux.history_clear
                                } else {
                                    ux.history_reset
                                },
                                Variant::Secondary,
                                metrics,
                            )
                            .id("ai.sidebar.reset")
                            .debug_selector(|| "ai.sidebar.reset".to_owned())
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if !searching {
                                        this.ai_panel.sidebar_scope = AiScopeFilter::All;
                                    } else if let Some(field) =
                                        this.ai_panel.sidebar_search.as_ref()
                                    {
                                        field.update(cx, |field, cx| field.set_text("", cx));
                                        window.focus(field.read(cx).focus_handle());
                                    }
                                    this.reset_history_position();
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            );
        } else {
            let updated: Vec<u64> = threads.iter().map(|conv| conv.updated_unix).collect();
            let today = copy::ai_ux::local_day_number(now);
            let mut headings = ai_history_sections(&updated, today, copy::ai_ux::local_day_number)
                .into_iter()
                .map(|(group, rows)| (rows.start, group))
                .peekable();
            for (idx, conv) in threads.into_iter().enumerate() {
                if let Some(&(start, group)) = headings.peek()
                    && start == idx
                {
                    headings.next();
                    let key = group.key();
                    list = list.child(
                        div()
                            .flex_none()
                            .w_full()
                            .min_w_0()
                            .px(metrics.scale(spacing::TIGHT))
                            .pt(metrics.scale(if idx == 0 {
                                spacing::HALF
                            } else {
                                spacing::TIGHT
                            }))
                            .text_size(metrics.caption_size())
                            .font_weight(metrics.medium_weight())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .truncate()
                            .debug_selector(move || format!("ai.sidebar.group.{key}"))
                            .child(group.heading(locale)),
                    );
                }
                list = list.child(self.history_row(
                    conv,
                    idx,
                    conv.id == active_conv_id,
                    &raw_query,
                    now,
                    cx,
                ));
            }
        }
        let results = (searching && count > 0).then(|| {
            let text = if count == 1 {
                ux.history_one.to_owned()
            } else {
                copy::fill_count(ux.history_count, count)
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::HALF))
                .gap(metrics.space(spacing::HALF))
                .text_size(metrics.caption_size())
                .debug_selector(|| "ai.sidebar.match_count".to_owned())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(div().flex_none().child(text))
                .child(div().min_w_0().truncate().child(ux.history_keys))
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(AI_SIDEBAR_WIDTH))
            .h_full()
            .min_h_0()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(if as_drawer {
                spacing::SNUG
            } else {
                spacing::TIGHT
            }))
            .when(as_drawer, |bar| {
                bar.bg(theme::swatch(palette::OVERLAY))
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
                    .rounded_r(px(radius::XLARGE))
                    .elevation(Elevation::Overlay)
            })
            .when(!as_drawer, |bar| bar.bg(theme::swatch(palette::CHROME)))
            .debug_selector(|| "ai.sidebar".to_owned())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .w_full()
                    .min_w_0()
                    .child(new_chat_button)
                    .child(collapse_button),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .id("ai.sidebar.search")
                    .debug_selector(|| "ai.sidebar.search".to_owned())
                    .on_key_down(cx.listener(Self::history_search_key))
                    .child(search_field),
            )
            .child(scope_pills)
            .children(results)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .relative()
                    .min_h_0()
                    .min_w_0()
                    .mr(-metrics.space(spacing::TIGHT))
                    .child(list)
                    .child(crate::app::scrollbar::bar(
                        "ai.sidebar.scrollbar",
                        self.ai_panel.sidebar_scroll.clone(),
                    )),
            )
    }
}
