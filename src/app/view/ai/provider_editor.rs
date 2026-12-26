//! The provider form is shared by Settings and the model dialog opened
//! from Chat. Keep the fields scrollable and the decisions in a fixed footer.
use super::*;

#[derive(Clone, Copy)]
enum ProviderCheck {
    Http,
    Reuse,
    Clear,
}

impl ProviderCheck {
    fn focus(self, editor: &AiProviderEditor) -> &gpui::FocusHandle {
        match self {
            Self::Http => &editor.http_focus,
            Self::Reuse => &editor.reuse_focus,
            Self::Clear => &editor.clear_focus,
        }
    }
}

impl ShelluneView {
    fn saved_key_source<'a>(&'a self, editor: &AiProviderEditor, cx: &App) -> Option<&'a str> {
        let provider = self.ai_providers.get(editor.id?)?;
        (provider.has_api_key() && editor.api_key.read(cx).text().trim().is_empty())
            .then(|| provider.base_url())
    }

    fn key_transfer_source<'a>(&'a self, editor: &AiProviderEditor, cx: &App) -> Option<&'a str> {
        let from = self.saved_key_source(editor, cx)?;
        let to = editor.base_url.read(cx).text().trim();
        (!editor.clear_api_key
            && from.trim_end_matches('/') != to.trim_end_matches('/')
            && shellune_core::check_ai_base_url(to, true).is_ok())
        .then_some(from)
    }

    pub(super) fn ai_allow_provider_key_use(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.ai_provider_editor.as_ref() else {
            return false;
        };
        if self
            .key_transfer_source(editor, cx)
            .is_none_or(|from| editor.reuse_key_from.as_deref() == Some(from))
        {
            return true;
        }
        self.ai_inline_focus_pending = Some(editor.reuse_focus.clone());
        self.ai_provider_reveal_field.set(true);
        let message = copy::ai_for(self.workspace.locale()).api_key_reuse_problem;
        self.report_ai_provider_form_error(message.to_owned(), cx);
        cx.notify();
        false
    }

    /// The same form is hosted in Settings and the Chat modal. Scroll the
    /// owning surface only for explicit keyboard navigation or a validation error.
    pub(super) fn reveal_provider_control(
        &self,
        focus: &gpui::FocusHandle,
    ) -> impl Fn(Vec<gpui::Bounds<gpui::Pixels>>, &mut Window, &mut App) + 'static {
        let scroll = self
            .chat_models
            .as_ref()
            .unwrap_or(&self.settings_scroll)
            .clone();
        let reveal = self.ai_provider_reveal_field.clone();
        let focus = focus.clone();
        move |bounds, window, _| {
            if focus.is_focused(window)
                && reveal.replace(false)
                && let (Some(first), Some(last)) = (bounds.first(), bounds.last())
            {
                reveal_settings_row(&scroll, first.union(last).dilate(px(5.)));
                window.request_animation_frame();
            }
        }
    }

    fn provider_check(
        &self,
        editor: &AiProviderEditor,
        check: ProviderCheck,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let source = self.key_transfer_source(editor, cx).map(str::to_owned);
        let (id, title, checked) = match check {
            ProviderCheck::Http => (
                "settings.ai.insecure_http_confirm",
                strings.insecure_http_confirm.to_owned(),
                editor.allow_insecure_http,
            ),
            ProviderCheck::Reuse => (
                "settings.ai.reuse_key",
                copy::fill(
                    strings.api_key_reuse,
                    &[
                        ("from", source.as_deref().unwrap_or_default()),
                        ("to", editor.base_url.read(cx).text().trim()),
                    ],
                ),
                editor.reuse_key_from == source,
            ),
            ProviderCheck::Clear => (
                "settings.ai.clear_key",
                strings.clear_api_key.to_owned(),
                editor.clear_api_key,
            ),
        };
        let generation = editor.generation;
        let revisions = editor.revisions;
        let control = div()
            .on_children_prepainted(self.reveal_provider_control(check.focus(editor)))
            .id(id)
            .debug_selector(move || id.to_owned())
            .track_focus(check.focus(editor))
            .focus(super::super::files_focus_ring)
            .flex()
            .items_start()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .rounded(metrics.radius_small())
            .when(!self.ai_provider_form_save_pending(), |row| {
                row.cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.ai_provider_form_save_pending() {
                            return;
                        }
                        let Some(editor) = view.ai_provider_editor.as_mut() else {
                            return;
                        };
                        editor.sync_inputs(cx);
                        if editor.generation != generation || editor.revisions != revisions {
                            cx.notify();
                            return;
                        }
                        match check {
                            ProviderCheck::Http => {
                                editor.allow_insecure_http = !checked;
                                editor.base_url_problem = None;
                                editor.base_url.update(cx, |f, cx| f.set_invalid(false, cx));
                            }
                            ProviderCheck::Reuse => {
                                editor.reuse_key_from = if checked { None } else { source.clone() }
                            }
                            ProviderCheck::Clear => {
                                editor.clear_api_key = !checked;
                                editor.reuse_key_from = None;
                            }
                        }
                        editor.cancel_requests();
                        editor.problem = None;
                        cx.notify();
                    }))
            })
            .child(components::checkbox_box(checked, metrics))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(title)),
            );
        match check {
            ProviderCheck::Clear => div().w_full().child(control),
            ProviderCheck::Http | ProviderCheck::Reuse => {
                components::banner(Tone::Warning, metrics)
                    .when(matches!(check, ProviderCheck::Http), |el| {
                        el.debug_selector(|| "settings.ai.insecure_http_banner".to_owned())
                    })
                    .child(control)
            }
        }
    }

    pub(super) fn render_ai_provider_editor(
        &self,
        editor: &AiProviderEditor,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let current_url = editor.base_url.read(cx).text().to_owned();
        let needs_http_confirm = ai_requires_insecure_http_confirmation(&current_url).is_some();
        let save_pending = self.ai_provider_form_save_pending();
        let is_editing_with_key = editor
            .id
            .and_then(|id| self.ai_providers.get(id))
            .is_some_and(AiProviderConfig::has_api_key);

        let mut preset_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.ai.presets".to_owned());
        for preset in AiProviderPreset::ALL {
            let selector = preset.selector();
            preset_row = preset_row.child(
                components::compact_button(
                    ai_preset_label(preset, self.workspace.locale()),
                    if editor.preset == preset {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ai_provider_apply_preset(preset, cx);
                    }))
                }),
            );
        }

        let protocol_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                components::compact_button(
                    strings.protocol_openai,
                    if editor.protocol == AiProtocol::OpenAiCompatible {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.openai")
                .debug_selector(|| "settings.ai.protocol.openai".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_provider_select_protocol(AiProtocol::OpenAiCompatible, cx);
                    }))
                }),
            )
            .child(
                components::compact_button(
                    strings.protocol_openai_responses,
                    if editor.protocol == AiProtocol::OpenAiResponses {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.responses")
                .debug_selector(|| "settings.ai.protocol.responses".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_provider_select_protocol(AiProtocol::OpenAiResponses, cx);
                    }))
                }),
            )
            .child(
                components::compact_button(
                    strings.protocol_anthropic,
                    if editor.protocol == AiProtocol::Anthropic {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.ai.protocol.anthropic")
                .debug_selector(|| "settings.ai.protocol.anthropic".to_owned())
                .when(!save_pending, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        this.ai_provider_select_protocol(AiProtocol::Anthropic, cx);
                    }))
                }),
            );

        let name_control = if save_pending {
            ai_read_only_field(
                editor.name.read(cx).text().to_owned(),
                "settings.ai.editor.name.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.name.clone().into_any_element()
        };
        let base_url_control = if save_pending {
            ai_read_only_field(
                editor.base_url.read(cx).text().to_owned(),
                "settings.ai.editor.base_url.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.base_url.clone().into_any_element()
        };
        let model_control = if save_pending {
            ai_read_only_field(
                editor.model.read(cx).text().to_owned(),
                "settings.ai.editor.model.disabled",
                metrics,
            )
            .into_any_element()
        } else {
            editor.model.clone().into_any_element()
        };
        let api_key_control = if save_pending {
            let key = editor.api_key.read(cx).text();
            let masked = if key.is_empty() {
                String::new()
            } else {
                "•".repeat(key.chars().count())
            };
            ai_read_only_field(masked, "settings.ai.editor.api_key.disabled", metrics)
                .into_any_element()
        } else {
            editor.api_key.clone().into_any_element()
        };

        let fetching_models = matches!(
            editor.models_state,
            Some(AiModelsFetchState::Running { .. })
        );
        let model_row = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(div().flex_1().min_w_0().child(model_control))
            .when(!save_pending, |row| {
                row.child(
                    components::compact_button_with_state(
                        if fetching_models {
                            strings.fetching_models
                        } else {
                            strings.fetch_models
                        },
                        Variant::Secondary,
                        if fetching_models {
                            ControlState::Disabled
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .flex_none()
                    .on_children_prepainted(self.reveal_provider_control(&editor.fetch_focus))
                    .id("settings.ai.editor.fetch_models")
                    .track_focus(&editor.fetch_focus)
                    .focus(super::super::files_focus_ring)
                    .debug_selector(|| "settings.ai.editor.fetch_models".to_owned())
                    .when(!fetching_models, |btn| {
                        btn.on_click(cx.listener(|this, _, window, cx| {
                            if let Some(editor) = this.ai_provider_editor.as_ref() {
                                window.focus(&editor.fetch_focus);
                            }
                            this.fetch_ai_provider_models(cx);
                        }))
                    }),
                )
            });

        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let model_catalog = self.provider_model_catalog(editor, cx);
        let fetch_status = match &editor.models_state {
            Some(AiModelsFetchState::Loaded { models }) if models.is_empty() => Some(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.models_empty),
            ),
            Some(AiModelsFetchState::Failed { message }) => Some(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.models.err".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(message.clone())),
                    ),
            ),
            Some(AiModelsFetchState::VaultLocked) => Some(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "settings.ai.models.locked".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.vault_locked_body),
                    ),
            ),
            _ => None,
        };

        // Multi-model chips + manual custom model ID addition (R2).
        let mut extra_models_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "settings.ai.editor.models".to_owned());
        if !editor.models.is_empty() && editor.models.len() <= 4 && !editor.model_dropdown_open {
            let mut chips = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));
            for (cidx, extra_model) in editor.models.iter().enumerate() {
                let model_label = extra_model.clone();
                let remove = if zh {
                    format!("移除 {extra_model}")
                } else {
                    format!("Remove {extra_model}")
                };
                chips = chips.child(
                    div()
                        .flex()
                        .max_w_full()
                        .min_w_0()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::HALF))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .bg(theme::swatch(palette::CARD))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(model_label)),
                        )
                        .when(!save_pending, |pill| {
                            pill.child(
                                components::icon_only_button(Icon::Close, metrics)
                                    .id(("settings.ai.editor.model.remove", cidx))
                                    .debug_selector(move || {
                                        format!("settings.ai.editor.model.remove.{cidx}")
                                    })
                                    .tooltip(components::tooltip(remove))
                                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                                        if let Some(ed) = this.ai_provider_editor.as_mut()
                                            && cidx < ed.models.len()
                                        {
                                            let id = ed.models[cidx].clone();
                                            ed.remove_model(&id);
                                        }
                                        cx.notify();
                                    })),
                            )
                        }),
                );
            }
            extra_models_section = extra_models_section.child(chips);
        }
        if !save_pending {
            let extra = editor.custom_model_input.read(cx);
            let has_input = !extra.text().trim().is_empty();
            let problem = editor
                .catalog
                .input_problem
                .as_ref()
                .filter(|(revision, _)| *revision == extra.revision())
                .map(|(_, problem)| copy::ai_book_problem_text(problem, self.workspace.locale()));
            extra_models_section = extra_models_section
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "settings.ai.editor.extra_input".into())
                                .child(editor.custom_model_input.clone()),
                        )
                        .child(
                            components::compact_button_with_state(
                                strings.add_model_btn,
                                Variant::Secondary,
                                if has_input {
                                    ControlState::Resting
                                } else {
                                    ControlState::Disabled
                                },
                                metrics,
                            )
                            .flex_none()
                            .id("settings.ai.editor.add_model")
                            .debug_selector(|| "settings.ai.editor.add_model".to_owned())
                            .when(has_input, |button| {
                                button.on_click(cx.listener(|this, _, _, cx| {
                                    this.submit_provider_models(cx);
                                }))
                            }),
                        ),
                )
                .children(ai_inline_problem(
                    "settings.ai.editor.extra_input.problem",
                    problem.as_deref(),
                    metrics,
                ));
        }

        // Generation options: max_output_limit, reasoning_effort (R2, R10).
        let mut effort_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.ai.editor.reasoning".to_owned());
        for (opt, label, sel) in [
            (
                None,
                strings.reasoning_default,
                "settings.ai.effort.default",
            ),
            (
                Some(AiReasoningEffort::Low),
                strings.reasoning_low,
                "settings.ai.effort.low",
            ),
            (
                Some(AiReasoningEffort::Medium),
                strings.reasoning_medium,
                "settings.ai.effort.medium",
            ),
            (
                Some(AiReasoningEffort::High),
                strings.reasoning_high,
                "settings.ai.effort.high",
            ),
        ] {
            let active = editor.reasoning_effort == opt;
            effort_row = effort_row.child(
                components::compact_button(
                    label,
                    if active {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(sel)
                .debug_selector(move || sel.to_owned())
                .when(!save_pending, |btn| {
                    btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                        if let Some(ed) = this.ai_provider_editor.as_mut() {
                            ed.reasoning_effort = opt;
                        }
                        cx.notify();
                    }))
                }),
            );
        }

        let expanded = editor.advanced || editor.max_output_problem.is_some();
        let field_order = [
            &editor.name,
            &editor.base_url,
            &editor.model,
            &editor.api_key,
            &editor.max_output_limit,
            &editor.custom_model_input,
        ]
        .map(|field| field.read(cx).focus_handle().clone());
        let field = |label, index: usize| {
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(move || format!("settings.ai.editor.row.{index}"))
                .on_children_prepainted(self.reveal_provider_control(&field_order[index]))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(label),
                )
        };
        let labelled = |label: &'static str, control: Div| {
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(label),
                )
                .child(control)
        };
        let mut fields = if self.chat_models.is_some() {
            div().flex().flex_col().w_full().min_w_0()
        } else {
            components::settings_surface_card(metrics)
        }
        .gap(metrics.space(spacing::SNUG));
        if editor.id.is_none() || expanded {
            fields = fields.child(labelled(strings.field_preset, preset_row));
        }
        fields = fields
            .child(field(strings.field_name, 0).child(name_control))
            .children(ai_inline_problem(
                "settings.ai.editor.name.problem",
                editor.name_problem.as_deref(),
                metrics,
            ));
        if editor.preset == AiProviderPreset::Custom || expanded {
            fields = fields.child(labelled(strings.field_protocol, protocol_row));
        }

        fields = fields
            .child(field(strings.field_base_url, 1).child(base_url_control))
            .children(ai_inline_problem(
                "settings.ai.editor.base_url.problem",
                editor.base_url_problem.as_deref(),
                metrics,
            ));
        if needs_http_confirm {
            fields = fields.child(self.provider_check(editor, ProviderCheck::Http, cx));
        }
        if self.key_transfer_source(editor, cx).is_some() {
            fields = fields.child(self.provider_check(editor, ProviderCheck::Reuse, cx));
        }

        fields = fields
            .child(field(strings.field_model, 2).child(model_row))
            .children(ai_inline_problem(
                "settings.ai.editor.model.problem",
                editor.model_problem.as_deref(),
                metrics,
            ))
            .child(field(strings.field_api_key, 3).child(api_key_control))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .debug_selector(|| "settings.ai.key.help".to_owned())
                    .child(if editor.clear_api_key {
                        strings.api_key_removing
                    } else if !is_editing_with_key {
                        strings.api_key_help
                    } else if editor.api_key.read(cx).text().trim().is_empty() {
                        strings.api_key_saved
                    } else {
                        strings.api_key_replacing
                    }),
            )
            .when(editor.protocol == AiProtocol::OpenAiResponses, |group| {
                group.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .whitespace_normal()
                        .debug_selector(|| "settings.ai.responses.help".to_owned())
                        .child(strings.protocol_responses_hint),
                )
            });

        if self.saved_key_source(editor, cx).is_some() {
            fields = fields.child(self.provider_check(editor, ProviderCheck::Clear, cx));
        }

        let mut form = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .capture_key_down(cx.listener(Self::ai_provider_key))
            .debug_selector(|| "settings.ai.editor".to_owned())
            .child(fields)
            .children(fetch_status)
            .children(model_catalog)
            .child(field(strings.field_models_extra, 5).child(extra_models_section));
        // The generation options stay folded behind one disclosure: few providers
        // need them, and a folded part must not read as a second card.
        form = form.child(
            components::disclosure(
                expanded,
                if zh {
                    "高级选项"
                } else {
                    "Advanced options"
                },
                if zh {
                    "最大输出上限与推理强度"
                } else {
                    "Max output limit and reasoning effort"
                },
                metrics,
            )
            .on_children_prepainted(self.reveal_provider_control(&editor.advanced_focus))
            .id("settings.ai.advanced")
            .track_focus(&editor.advanced_focus)
            .focus(super::super::files_focus_ring)
            .debug_selector(|| "settings.ai.advanced".to_owned())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(editor) = this.ai_provider_editor.as_mut() {
                    editor.advanced = !editor.advanced;
                    cx.notify();
                }
            })),
        );
        if expanded {
            let advanced = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::SNUG))
                .child(field(strings.field_max_output, 4).child(editor.max_output_limit.clone()))
                .children(ai_inline_problem(
                    "settings.ai.editor.max_output.problem",
                    editor.max_output_problem.as_deref(),
                    metrics,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.label_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(strings.field_reasoning_effort),
                        )
                        .child(effort_row),
                );
            form = form.child(
                components::form_group(
                    Icon::Settings,
                    if zh { "生成参数" } else { "Generation" },
                    metrics,
                )
                .child(advanced),
            );
        }
        form
    }

    pub(in crate::app::view) fn ai_provider_footer(
        &self,
        editor: &AiProviderEditor,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let test_running = matches!(
            editor.test_state,
            Some(AiConnectionTestState::Running { .. })
        );
        let save_pending = self.ai_provider_form_save_pending();
        let mut form = div()
            .debug_selector(|| "settings.ai.editor.footer".to_owned())
            .capture_key_down(cx.listener(Self::ai_provider_key))
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .py(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE));
        if self.ai_provider_leave.is_some() {
            return form.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "settings.ai.editor.discard_guard".to_owned())
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.provider_discard_prompt),
                    )
                    .child(
                        components::compact_button(
                            strings.provider_keep_editing,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("settings.ai.editor.keep")
                        .track_focus(&self.ai_leave_actions[0])
                        .focus(super::super::files_focus_ring)
                        .debug_selector(|| "settings.ai.editor.keep".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.keep_ai_provider_editor(window, cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            strings.provider_discard_confirm,
                            Variant::Danger,
                            metrics,
                        )
                        .id("settings.ai.editor.discard")
                        .track_focus(&self.ai_leave_actions[1])
                        .focus(super::super::files_focus_ring)
                        .debug_selector(|| "settings.ai.editor.discard".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.discard_ai_provider_editor(window, cx);
                            },
                        )),
                    ),
            );
        }

        if let Some(problem) = editor.problem.as_ref() {
            form = form.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "settings.ai.editor.problem".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(problem.clone())),
                    ),
            );
        }

        match editor.test_state.as_ref() {
            Some(AiConnectionTestState::Succeeded { elapsed_ms }) => {
                let ms = elapsed_ms.to_string();
                let label = copy::fill(strings.test_connection_ok, &[("ms", &ms)]);
                form = form.child(
                    components::banner(Tone::Positive, metrics)
                        .debug_selector(|| "settings.ai.editor.test.ok".to_owned())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(label)),
                        ),
                );
            }
            Some(AiConnectionTestState::Failed { message }) => {
                form = form.child(
                    components::banner(Tone::Danger, metrics)
                        .debug_selector(|| "settings.ai.editor.test.err".to_owned())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(message.clone())),
                        ),
                );
            }
            Some(AiConnectionTestState::VaultLocked) => {
                form = form.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "settings.ai.editor.test.vault_locked".to_owned())
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(strings.vault_locked_body),
                        )
                        .child(
                            components::compact_button(
                                strings.unlock_vault,
                                Variant::Primary,
                                metrics,
                            )
                            .flex_none()
                            .id("settings.ai.editor.test.unlock")
                            .debug_selector(|| "settings.ai.editor.test.unlock".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.security_begin(Vec::new(), cx);
                                },
                            )),
                        ),
                );
            }
            Some(AiConnectionTestState::Running { .. }) | None => {}
        }

        let footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .child(if test_running {
                        components::compact_button(strings.cancel_test, Variant::Secondary, metrics)
                            .id("settings.ai.editor.test.cancel")
                            .track_focus(&editor.action_focus[0])
                            .focus(super::super::files_focus_ring)
                            .debug_selector(|| "settings.ai.editor.test.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cancel_ai_provider_connection_test(cx);
                            }))
                            .into_any_element()
                    } else {
                        components::compact_button_with_state(
                            strings.test_connection,
                            Variant::Secondary,
                            if save_pending {
                                ControlState::Disabled
                            } else {
                                ControlState::Resting
                            },
                            metrics,
                        )
                        .id("settings.ai.editor.test")
                        .track_focus(&editor.action_focus[0])
                        .focus(super::super::files_focus_ring)
                        .debug_selector(|| "settings.ai.editor.test".to_owned())
                        .when(!save_pending, |button| {
                            button.on_click(cx.listener(|this, _event, window, cx| {
                                this.remember_ai_provider_editor_focus(window, cx);
                                this.test_ai_provider_connection(cx);
                            }))
                        })
                        .into_any_element()
                    })
                    .when(test_running, |row| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::HALF))
                                .debug_selector(|| "settings.ai.editor.test.running".to_owned())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(components::loading_indicator(metrics))
                                .child(strings.testing_connection),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::compact_button_with_state(
                            strings.cancel,
                            Variant::Ghost,
                            if save_pending {
                                ControlState::Disabled
                            } else {
                                ControlState::Resting
                            },
                            metrics,
                        )
                        .id("settings.ai.editor.cancel")
                        .track_focus(&editor.action_focus[1])
                        .focus(super::super::files_focus_ring)
                        .debug_selector(|| "settings.ai.editor.cancel".to_owned())
                        .when(!save_pending, |button| {
                            button.on_click(cx.listener(|this, _event, window, cx| {
                                this.remember_ai_provider_editor_focus(window, cx);
                                if this.request_ai_provider_editor_leave(
                                    AiProviderLeaveIntent::Cancel,
                                    cx,
                                ) {
                                    this.close_ai_provider_editor(cx);
                                    this.return_from_chat_models(cx);
                                }
                            }))
                        }),
                    )
                    .child(
                        components::compact_button_with_state(
                            if save_pending {
                                strings.saving_provider
                            } else {
                                strings.save_provider
                            },
                            Variant::Primary,
                            if save_pending {
                                ControlState::Disabled
                            } else {
                                ControlState::Resting
                            },
                            metrics,
                        )
                        .id("settings.ai.editor.save")
                        .track_focus(&editor.action_focus[2])
                        .focus(super::super::files_focus_ring)
                        .debug_selector(|| "settings.ai.editor.save".to_owned())
                        .when(!save_pending, |button| {
                            button.on_click(cx.listener(|this, _event, window, cx| {
                                this.remember_ai_provider_editor_focus(window, cx);
                                this.save_ai_provider_editor(cx);
                            }))
                        }),
                    )
                    .when(save_pending, |row| {
                        row.child(
                            div()
                                .debug_selector(|| "settings.ai.editor.saving".to_owned())
                                .child(components::loading_indicator(metrics)),
                        )
                    }),
            );

        form.child(footer)
    }

    pub(in crate::app::view) fn ai_provider_heading(
        &self,
        editor: &AiProviderEditor,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let typed_name = editor.name.read(cx).text().trim().to_owned();
        let head_name = if typed_name.is_empty() {
            ai_preset_label(editor.preset, self.workspace.locale()).to_owned()
        } else {
            typed_name
        };
        div()
            .flex_none()
            .debug_selector(|| "settings.crumb".to_owned())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                components::icon_label_button(
                    Icon::ChevronLeft,
                    if zh { "返回列表" } else { "Back to list" },
                    Variant::Ghost,
                    metrics,
                )
                .id("settings.ai.editor.back")
                .debug_selector(|| "settings.ai.editor.back".to_owned())
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.remember_ai_provider_editor_focus(window, cx);
                    if this.request_ai_provider_editor_leave(AiProviderLeaveIntent::Cancel, cx) {
                        this.close_ai_provider_editor(cx);
                        this.return_from_chat_models(cx);
                    }
                })),
            )
            .child(
                div()
                    .flex_none()
                    .min_w_0()
                    .debug_selector(|| "header.title".to_owned())
                    .text_size(metrics.heading_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(if editor.id.is_some() {
                        if zh {
                            "编辑提供商"
                        } else {
                            "Edit provider"
                        }
                    } else if zh {
                        "新增提供商"
                    } else {
                        "Add provider"
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(head_name)),
            )
    }

    fn submit_provider_models(&mut self, cx: &mut Context<Self>) {
        if self.ai_provider_form_save_pending() || self.ai_provider_leave.is_some() {
            return;
        }
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.accept_model_input(cx);
            self.ai_inline_focus_pending =
                Some(editor.custom_model_input.read(cx).focus_handle().clone());
            self.ai_provider_reveal_field.set(true);
            cx.notify();
        }
    }

    fn ai_provider_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = event.keystroke.modifiers;
        if event.keystroke.key == "enter"
            && m.number_of_modifiers() == 0
            && let Some(editor) = self.ai_provider_editor.as_ref()
            && editor
                .custom_model_input
                .read(cx)
                .focus_handle()
                .is_focused(window)
            && !editor.custom_model_input.read(cx).is_composing()
        {
            if !event.is_held {
                self.submit_provider_models(cx);
            }
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key != "tab"
            || m.alt
            || m.control
            || m.platform
            || self.ai_provider_form_save_pending()
        {
            return;
        }
        if self.ai_provider_leave.is_some() {
            let next = usize::from(self.ai_leave_actions[0].is_focused(window));
            window.focus(&self.ai_leave_actions[next]);
        } else {
            let Some(editor) = self.ai_provider_editor.as_ref() else {
                return;
            };
            let fields = [
                &editor.name,
                &editor.base_url,
                &editor.model,
                &editor.api_key,
                &editor.custom_model_input,
                &editor.model_filter,
                &editor.max_output_limit,
            ];
            if fields.iter().any(|field| field.read(cx).is_composing()) {
                return;
            }
            let mut order = vec![
                editor.name.read(cx).focus_handle(),
                editor.base_url.read(cx).focus_handle(),
            ];
            if ai_requires_insecure_http_confirmation(editor.base_url.read(cx).text()).is_some() {
                order.push(&editor.http_focus);
            }
            if self.key_transfer_source(editor, cx).is_some() {
                order.push(&editor.reuse_focus);
            }
            order.push(editor.model.read(cx).focus_handle());
            order.push(&editor.fetch_focus);
            order.push(editor.api_key.read(cx).focus_handle());
            if self.saved_key_source(editor, cx).is_some() {
                order.push(&editor.clear_focus);
            }
            if editor.model_choices(cx).total > 0 {
                order.push(&editor.catalog_focus);
                if editor.model_dropdown_open {
                    order.push(editor.model_filter.read(cx).focus_handle());
                }
            }
            order.push(editor.custom_model_input.read(cx).focus_handle());
            order.push(&editor.advanced_focus);
            if editor.advanced || editor.max_output_problem.is_some() {
                order.push(editor.max_output_limit.read(cx).focus_handle());
            }
            let controls = order.len();
            order.extend(editor.action_focus.iter());
            let Some(index) = order.iter().position(|focus| focus.is_focused(window)) else {
                return;
            };
            let delta = if m.shift { order.len() - 1 } else { 1 };
            let next = (index + delta) % order.len();
            self.settings_pending_reveal.set(false);
            self.settings_pending_reveal_item.set(None);
            self.ai_provider_reveal_field.set(next < controls);
            window.focus(order[next]);
        }
        cx.stop_propagation();
        cx.notify();
    }
}
