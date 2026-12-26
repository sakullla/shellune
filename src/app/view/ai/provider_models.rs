//! Shared model discovery list in the provider form and Chat dialog.
use super::*;
use crate::app::scrollbar;

impl ShelluneView {
    pub(in crate::app::view) fn settle_model_discovery(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        if std::mem::take(&mut editor.catalog.reveal_on_fetch)
            && editor.fetch_focus.is_focused(window)
            && self.palette.is_none()
            && self.ai_inline_focus_pending.is_none()
            && !self.question_open()
            && !self.security_dialog_open()
        {
            self.set_provider_models_open(true, cx);
        }
    }

    pub(super) fn set_provider_models_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() || self.ai_provider_leave.is_some() {
            return;
        }
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.model_dropdown_open = open;
            editor.catalog.reset();
            editor
                .model_filter
                .update(cx, |field, cx| field.set_text("", cx));
            let field = if open {
                &editor.model_filter
            } else {
                &editor.model
            };
            self.settings_pending_reveal.set(false);
            self.settings_pending_reveal_item.set(None);
            self.ai_inline_focus_pending = Some(field.read(cx).focus_handle().clone());
            self.ai_provider_reveal_field.set(true);
            cx.notify();
        }
    }

    fn provider_models_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.alt
            || modifiers.platform
            || modifiers.control
            || self.ai_provider_form_save_pending()
            || self.ai_provider_leave.is_some()
        {
            return;
        }
        let Some(editor) = self.ai_provider_editor.as_mut() else {
            return;
        };
        let filter = editor.model_filter.read(cx);
        if filter.is_composing() || !filter.focus_handle().is_focused(window) {
            return;
        }
        let rows = editor.model_choices(cx);
        let current = editor.catalog.cursor.get();
        let next = match event.keystroke.key.as_str() {
            "up" => current.saturating_sub(1),
            "down" => current + 1,
            "pageup" => current.saturating_sub(AI_MODEL_ROWS),
            "pagedown" => current + AI_MODEL_ROWS,
            "enter" => {
                if !event.is_held
                    && let Some(model) = rows.visible.get(current)
                {
                    editor.choose_model(model, modifiers.shift, cx);
                }
                current
            }
            _ => return,
        };
        editor
            .catalog
            .move_to(next.min(rows.visible.len().saturating_sub(1)));
        self.ai_provider_reveal_field.set(true);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn provider_model_catalog(
        &self,
        editor: &AiProviderEditor,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let rows = editor.model_choices(cx);
        if rows.total == 0 {
            return None;
        }
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let open = editor.model_dropdown_open;
        let selected_only = editor.catalog.selected_only;
        let shown = rows.visible.len();
        let title = copy::fill(
            strings.models_dropdown_title,
            &[
                ("shown", &shown.to_string()),
                ("total", &rows.total.to_string()),
            ],
        );
        let count = rows.selected.len();
        let enabled = if zh {
            format!("已选 {count}")
        } else {
            format!("{count} selected")
        };
        let locked = self.ai_provider_form_save_pending() || self.ai_provider_leave.is_some();

        let toggle = div()
            .on_children_prepainted(self.reveal_provider_control(&editor.catalog_focus))
            .id("settings.ai.models.toggle")
            .track_focus(&editor.catalog_focus)
            .focus(super::super::files_focus_ring)
            .debug_selector(|| "settings.ai.models.toggle".into())
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .h(metrics.compact_control_height())
            .when(!locked, |el| {
                el.cursor_pointer().on_click(
                    cx.listener(move |view, _, _, cx| view.set_provider_models_open(!open, cx)),
                )
            })
            .child(icons::icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics.icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .when(!open, |el| {
                el.child(components::settings_pill_badge(
                    enabled.clone(),
                    Tone::Neutral,
                    metrics,
                ))
            });
        let header = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(toggle)
            .when(open, |el| {
                el.child(
                    components::compact_button(
                        enabled,
                        if selected_only {
                            Variant::Secondary
                        } else {
                            Variant::Ghost
                        },
                        metrics,
                    )
                    .id("settings.ai.models.enabled")
                    .debug_selector(|| "settings.ai.models.enabled".into())
                    .when(selected_only, |button| {
                        button
                            .bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .tooltip(components::tooltip(match (zh, selected_only) {
                        (true, true) => "显示全部模型",
                        (true, false) => "只看已选模型",
                        (false, true) => "Show all models",
                        (false, false) => "Show selected models only",
                    }))
                    .when(!locked, |button| {
                        button.on_click(cx.listener(|view, _, window, cx| {
                            if let Some(editor) = view.ai_provider_editor.as_mut() {
                                editor.catalog.selected_only = !editor.catalog.selected_only;
                                window.focus(editor.model_filter.read(cx).focus_handle());
                                cx.notify();
                            }
                        }))
                    }),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .w(metrics.scale(AI_OPTION_FIELD_WIDTH))
                        .debug_selector(|| "settings.ai.models.filter".into())
                        .child(editor.model_filter.clone()),
                )
            });
        let mut catalog = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "settings.ai.models.list".into())
            .child(header);
        if !open {
            return Some(catalog);
        }

        let filter = editor.model_filter.read(cx);
        let problem = editor
            .catalog
            .choice_problem
            .as_ref()
            .map(|problem| copy::ai_book_problem_text(problem, self.workspace.locale()));
        catalog = catalog
            .capture_key_down(cx.listener(Self::provider_models_key))
            .on_children_prepainted(self.reveal_provider_control(filter.focus_handle()))
            .children(ai_inline_problem(
                "settings.ai.models.choice.problem",
                problem.as_deref(),
                metrics,
            ));
        // Filtering must not move the field, the pointer target or the
        // surrounding form. Reserve the same rows even for an empty result.
        let row_height = metrics.scale(AI_MODEL_ROW_HEIGHT);
        let results_height = row_height * rows.total.min(AI_MODEL_ROWS) as f32;
        if shown == 0 {
            let empty = copy::fill(
                strings.models_dropdown_empty_match,
                &[("query", filter.text().trim())],
            );
            return Some(
                catalog.child(
                    div()
                        .debug_selector(|| "settings.ai.models.empty".into())
                        .h(results_height
                            + metrics.compact_control_height()
                            + metrics.space(spacing::HALF))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(empty),
                        )
                        .when(!locked, |row| {
                            row.child(
                                components::compact_button(
                                    if zh { "重置筛选" } else { "Reset filters" },
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id("settings.ai.models.reset")
                                .debug_selector(|| "settings.ai.models.reset".into())
                                .on_click(cx.listener(
                                    |view, _, _, cx| view.set_provider_models_open(true, cx),
                                )),
                            )
                        }),
                ),
            );
        }

        let all_selected = rows.all_selected;
        let can_toggle = !locked && (shown > 1 || rows.visible[0] != rows.primary);
        let tools = div()
            .h(metrics.compact_control_height())
            .flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(if zh {
                        "↑ ↓ 选择　回车设为默认　Shift + 回车勾选"
                    } else {
                        "↑ ↓ Navigate   Enter for default   Shift + Enter to toggle"
                    }),
            )
            .when(can_toggle, |el| {
                el.child(
                    components::compact_button(
                        match (zh, all_selected) {
                            (true, false) => "选中全部结果",
                            (false, false) => "Select results",
                            (true, true) => "取消勾选（保留默认）",
                            (false, true) => "Clear except default",
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .id("settings.ai.models.all")
                    .debug_selector(|| "settings.ai.models.all".into())
                    .on_click(cx.listener(|view, _, _, cx| {
                        if !view.ai_provider_form_save_pending()
                            && let Some(ed) = view.ai_provider_editor.as_mut()
                        {
                            ed.toggle_matching_models(cx);
                            cx.notify();
                        }
                    })),
                )
            });
        let cursor = editor.catalog.cursor.get();
        let focus = filter.focus_handle().clone();
        let view = cx.entity().downgrade();
        let list = gpui::uniform_list(
            "settings.ai.models.scroll",
            shown,
            move |range, window, _| {
                range
                    .map(|index| {
                        let id = &rows.visible[index];
                        let primary = rows.primary == *id;
                        let checked = rows.selected.contains(id);
                        let current = cursor == index && focus.is_focused(window);
                        let choose = |toggle| {
                            let view = view.clone();
                            let id = id.clone();
                            let focus = focus.clone();
                            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                let _ = view.update(cx, |this, cx| {
                                    if this.ai_provider_form_save_pending()
                                        || this.ai_provider_leave.is_some()
                                    {
                                        return;
                                    }
                                    if let Some(ed) = this.ai_provider_editor.as_mut() {
                                        ed.catalog.cursor.set(index);
                                        ed.choose_model(&id, toggle, cx);
                                        window.focus(&focus);
                                        cx.notify();
                                    }
                                });
                            }
                        };
                        div()
                            .id(("settings.ai.model.pick", index))
                            .debug_selector(move || format!("settings.ai.model.pick.{index}"))
                            .flex()
                            .w_full()
                            .min_w_0()
                            .h(row_height)
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .px(metrics.space(spacing::TIGHT))
                            .rounded(metrics.radius_small())
                            .when(current, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
                            .when(!locked, |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                                    .on_click(choose(false))
                            })
                            .child(
                                div()
                                    .id(("settings.ai.model.toggle", index))
                                    .debug_selector(move || {
                                        format!("settings.ai.model.toggle.{index}")
                                    })
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(!locked && !primary, |button| {
                                        button.on_click(choose(true))
                                    })
                                    .child(components::checkbox_box(checked, metrics)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .when(current, |label| {
                                        label
                                            .debug_selector(|| "settings.ai.model.current".into())
                                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                                    })
                                    .child(id.clone()),
                            )
                            .when(primary, |r| {
                                r.child(components::settings_pill_badge(
                                    strings.default_badge,
                                    Tone::Accent,
                                    metrics,
                                ))
                            })
                            .tooltip(components::tooltip(id.clone()))
                    })
                    .collect()
            },
        )
        .track_scroll(editor.catalog.scroll.clone())
        .debug_selector(|| "settings.ai.models.scroll".into())
        .w_full()
        .h(results_height)
        .when(shown > AI_MODEL_ROWS, |list| {
            list.pr(metrics.space(spacing::SNUG))
        });
        Some(
            catalog.child(tools).child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .child(list)
                    .child(scrollbar::for_list(
                        "settings.ai.models.scrollbar",
                        &editor.catalog.scroll,
                    )),
            ),
        )
    }
}
