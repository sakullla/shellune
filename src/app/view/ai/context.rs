//! User-selected context. Keep attachments in the composer and open large
//! previews over the transcript, so inspecting a file never moves the input.
use super::*;
use crate::app::scrollbar;

const PREVIEW_BODY_HEIGHT: f32 = 222.;
const PREVIEW_MAX_VIEWPORT_FRACTION: f32 = 0.32;

fn chip_title(chip: &ContextChip, summary: &str, locale: copy::Locale) -> (Icon, String) {
    let ux = copy::ai_ux::ai_ux_for(locale);
    let named = |kind: &str, name: &str| {
        if name.trim().is_empty() {
            kind.to_owned()
        } else {
            format!("{kind} · {}", name.trim())
        }
    };
    let (icon, label) = match chip {
        ContextChip::SelectedTerminalText { label, .. } => (
            Icon::Terminal,
            named(ux.chip_selection, label.as_deref().unwrap_or_default()),
        ),
        ContextChip::RecentTerminalOutput { label, lines, .. } => (
            Icon::Rows,
            copy::fill(
                ux.chip_recent,
                &[
                    ("source", label.as_deref().unwrap_or(ux.chip_output)),
                    ("lines", &lines.to_string()),
                ],
            ),
        ),
        ContextChip::CommandBlock(block) if block.command.trim().is_empty() => {
            (Icon::Play, ux.chip_command.to_owned())
        }
        ContextChip::CommandBlock(_) => (Icon::Play, summary.to_owned()),
        ContextChip::HostMetadata(host) => (Icon::Server, named(ux.chip_host, &host.name)),
        ContextChip::Note(note) => (Icon::File, named(ux.chip_note, &note.title)),
        ContextChip::File(file) => (
            Icon::File,
            named(
                ux.chip_file,
                file.path.rsplit(['/', '\\']).next().unwrap_or_default(),
            ),
        ),
        ContextChip::Monitor(monitor) => (
            Icon::Monitor,
            named(
                monitor_sources::title(monitor.scope, locale),
                &monitor.session_label,
            ),
        ),
        ContextChip::Snippet(snippet) => (Icon::Terminal, named(ux.chip_snippet, &snippet.name)),
        ContextChip::Image(_) => (Icon::File, summary.to_owned()),
    };
    (icon, label.replace(['\n', '\r', '\t'], " "))
}

fn chip_detail(chip: &ContextChip, label: &str, locale: copy::Locale) -> String {
    let ux = copy::ai_ux::ai_ux_for(locale);
    match chip {
        ContextChip::File(file) => {
            let source = match file.source {
                FileContextSource::Local => ux.chip_local,
                FileContextSource::Sftp => file.session_label.as_deref().unwrap_or("SFTP"),
            };
            format!("{source} · {}", file.path)
        }
        ContextChip::Monitor(monitor) => {
            let title = format!("{} · {label}", ux.chip_monitor);
            match monitor.captured_at_ms {
                Some(at) => format!(
                    "{title} · {}",
                    crate::app::monitor::format_age(
                        shellune_core::monitor::now_unix_ms(),
                        at,
                        locale
                    )
                ),
                None => title,
            }
        }
        ContextChip::CommandBlock(block) => {
            let mut parts = vec![ux.chip_command.to_owned()];
            if let Some(code) = block.exit_code {
                parts.push(copy::fill(ux.chip_exit, &[("code", &code.to_string())]));
            }
            if let Some(dir) = block.cwd.as_ref().filter(|dir| !dir.trim().is_empty()) {
                parts.push(dir.clone());
            }
            parts.join(" · ")
        }
        _ => label.to_owned(),
    }
    .replace(['\n', '\r', '\t'], " ")
}

impl ShelluneView {
    pub(super) fn ai_context_chips_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let panel = &self.ai_panel;
        let count = panel.context.len() + panel.incoming_files.len();
        if count == 0 {
            return None;
        }
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let gap = metrics.space(spacing::HAIRLINE);
        let mut row = div()
            .id("ai.context.chips")
            .debug_selector(|| "ai.context.chips".to_owned())
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .max_h(metrics.hit_target() * 2. + gap)
            .pr(metrics.space(spacing::TIGHT))
            .track_scroll(&panel.chip_scroll)
            .overflow_y_scroll()
            .gap(gap);
        let mut originals = 0;
        let redact = self.ai_redact_context();
        for (idx, (chip, summary)) in panel
            .context
            .chips()
            .iter()
            .zip(panel.context.summaries())
            .enumerate()
        {
            let selected = panel.preview_chip == Some(idx);
            let original = chip.is_redactable() && !chip.redacts_with(redact);
            originals += usize::from(original);
            let border = if selected {
                palette::ACCENT
            } else if original {
                palette::WARNING
            } else {
                palette::BORDER
            };
            let bg = if selected {
                palette::ACCENT_TINT
            } else {
                palette::RAISED
            };
            let fg = if selected {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_PRIMARY
            };
            let (icon, label) = chip_title(chip, &summary.label, locale);
            let tip = match chip {
                ContextChip::File(_) | ContextChip::Monitor(_) => chip_detail(chip, &label, locale),
                _ => label.clone(),
            };
            let version = panel.context.version();
            let remove_version = version.clone();
            let thumb = if let Some(image) = &summary.image {
                gpui::img(image.clone())
                    .flex_none()
                    .size(metrics.small_icon_size())
                    .rounded(metrics.radius_small())
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element()
            } else {
                icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(if selected { fg } else { palette::TEXT_MUTED }),
                )
                .flex_none()
                .into_any_element()
            };
            row = row.child(
                div()
                    .id(("ai.chip.body", idx))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .max_w_full()
                    .h(metrics.hit_target())
                    .gap(gap)
                    .pl(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_small())
                    .border_1()
                    .border_color(theme::swatch(border))
                    .bg(theme::swatch(bg))
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme::swatch(palette::ACCENT)))
                    .tooltip(components::tooltip(format!(
                        "{tip}\n{}",
                        strings.chip_preview_hint
                    )))
                    .debug_selector(move || format!("ai.chip.{idx}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.ai_panel.context.matches_version(&version) {
                            return;
                        }
                        let index = (this.ai_panel.preview_chip != Some(idx)).then_some(idx);
                        this.ai_panel.set_preview_chip(index);
                        if let Some(area) = &this.ai_panel.prompt {
                            let area = area.read(cx);
                            if index.is_some() {
                                let text = area.text();
                                if text.trim_start().starts_with('/') {
                                    this.ai_panel.slash_dismissed_text = Some(text.to_owned());
                                }
                                if area
                                    .completion_prefix()
                                    .and_then(parse_ai_mention_token)
                                    .is_some()
                                {
                                    this.ai_panel.mention_dismissed_text = Some(text.to_owned());
                                }
                            }
                            window.focus(area.focus_handle());
                        }
                        cx.notify();
                    }))
                    .child(thumb)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(fg))
                            .child(components::line_text(label.clone())),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .flex_none()
                            .id(("ai.chip.remove", idx))
                            .debug_selector(move || format!("ai.chip.remove.{idx}"))
                            .tooltip(components::tooltip(copy::fill(
                                ux.chip_remove,
                                &[("name", &label)],
                            )))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.ai_panel.context.matches_version(&remove_version) {
                                    this.ai_remove_context_chip(idx, cx);
                                }
                            })),
                    ),
            );
        }
        for (index, file) in panel.incoming_files.iter().enumerate() {
            row = row.child(self.incoming_file_chip(index, file, cx));
        }
        let (hint, color) = if originals > 0 {
            (
                copy::fill(ux.chip_originals, &[("count", &originals.to_string())]),
                palette::WARNING,
            )
        } else {
            (
                copy::fill(
                    ux.chip_summary,
                    &[("count", &panel.context.len().to_string())],
                ),
                palette::TEXT_MUTED,
            )
        };
        let hint = if !panel.incoming_files.is_empty() && originals == 0 {
            ux.wait_files.to_owned()
        } else {
            hint
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .pl(metrics.space(spacing::SNUG))
                .pr(gap)
                .pt(metrics.space(spacing::TIGHT))
                .pb(gap)
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE))
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .child(row)
                        .child(scrollbar::bar(
                            "ai.chips.scrollbar",
                            panel.chip_scroll.clone(),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .gap(gap)
                        .pr(metrics.space(spacing::TIGHT))
                        .debug_selector(|| "ai.privacy_hint".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(color))
                        .child(
                            icons::icon(
                                Icon::Info,
                                metrics.small_icon_size(),
                                theme::swatch(color),
                            )
                            .flex_none(),
                        )
                        .child(
                            div()
                                .id("ai.privacy_hint.text")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .tooltip(components::tooltip(format!(
                                    "{hint}\n{}",
                                    strings.context_privacy_hint
                                )))
                                .child(components::line_text(hint)),
                        ),
                ),
        )
    }

    fn ai_chip_redaction_row(
        &self,
        index: usize,
        chip: &ContextChip,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if count == 0 {
            return None;
        }
        let metrics = self.metrics();
        let linkage = copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale());
        let lifted = chip.is_unredacted();
        let version = self.ai_panel.context.version();
        let words = copy::fill(
            if lifted {
                linkage.chip_unredacted_note
            } else {
                linkage.chip_redacted_count
            },
            &[("count", &count.to_string())],
        );
        let (button_label, tone) = if lifted {
            (linkage.chip_redact_again, palette::WARNING)
        } else {
            (linkage.chip_send_original, palette::TEXT_MUTED)
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "ai.chip.preview.redaction".to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(tone))
                        .debug_selector(|| "ai.chip.preview.redacted".to_owned())
                        .child(SharedString::from(words)),
                )
                .child(
                    components::compact_button(button_label, Variant::Ghost, metrics)
                        .flex_none()
                        .id("ai.chip.preview.unredact")
                        .debug_selector(|| "ai.chip.preview.unredact".to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if this.ai_panel.preview_chip == Some(index)
                                && this.ai_panel.context.matches_version(&version)
                            {
                                this.ai_set_chip_unredacted(index, !lifted, cx);
                            }
                        })),
                ),
        )
    }

    /// Preview the bounded, redacted body or the exact prompt section for one attachment.
    pub(super) fn ai_chip_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let panel = &self.ai_panel;
        let index = panel.preview_chip?;
        let chip = panel.context.chips().get(index)?;
        let summary = &panel.context.summaries()[index];
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = copy::ai_ux::ai_ux_for(locale);
        let strings = copy::ai_for(locale);
        let (_, label) = chip_title(chip, &summary.label, locale);
        let detail = chip_detail(chip, &label, locale);
        let is_image = matches!(chip, ContextChip::Image(_));
        let format = panel.preview_format && !is_image;
        let preview = panel
            .context
            .preview(index, self.ai_redact_context(), format)?;
        let size_label = match chip {
            ContextChip::Image(img) => format!("{} KiB", img.byte_len.div_ceil(1024)),
            _ => copy::fill(
                strings.chip_preview_size,
                &[
                    ("chars", &preview.chars.to_string()),
                    ("lines", &preview.lines.to_string()),
                ],
            ),
        };
        let redaction = self.ai_chip_redaction_row(index, chip, preview.redactions, cx);
        let tight = metrics.space(spacing::TIGHT);
        let pad = metrics.space(spacing::SNUG);
        let height = metrics
            .scale(PREVIEW_BODY_HEIGHT)
            .min(self.viewport_height * PREVIEW_MAX_VIEWPORT_FRACTION);
        let version = panel.context.version();
        let mut header = div()
            .flex()
            .items_center()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(tight);
        if !is_image {
            let mut choices = components::segmented(metrics)
                .flex_none()
                .gap(px(components::HAIRLINE_WIDTH))
                .p(px(components::HAIRLINE_WIDTH));
            for (value, label, id) in [
                (false, ux.chip_body, "ai.chip.preview.content"),
                (true, ux.chip_prompt, "ai.chip.preview.prompt"),
            ] {
                let epoch = version.clone();
                choices = choices.child(
                    components::segment(label, value == format, metrics)
                        .px(metrics.space(spacing::HALF))
                        .text_size(metrics.caption_size())
                        .id(id)
                        .debug_selector(move || id.to_owned())
                        .when(value, |choice| {
                            choice.tooltip(components::tooltip(ux.chip_show_prompt))
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if view.ai_panel.preview_chip == Some(index)
                                && view.ai_panel.context.matches_version(&epoch)
                                && view.ai_panel.preview_format != value
                            {
                                view.ai_panel.preview_format = value;
                                view.ai_panel.preview_scroll.set_offset(Default::default());
                                cx.notify();
                            }
                        })),
                );
            }
            header = header.child(choices);
        }
        header = header
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .id("ai.chip.preview.size")
                    .debug_selector(|| "ai.chip.preview.size".to_owned())
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .tooltip(components::tooltip(size_label.clone()))
                    .child(components::line_text(size_label)),
            )
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id("ai.chip.preview.close")
                    .debug_selector(|| "ai.chip.preview.close".to_owned())
                    .tooltip(components::tooltip(ux.chip_preview_close))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.ai_panel.preview_chip == Some(index)
                            && this.ai_panel.context.matches_version(&version)
                        {
                            this.ai_panel.set_preview_chip(None);
                            if let Some(area) = &this.ai_panel.prompt {
                                window.focus(area.read(cx).focus_handle());
                            }
                            cx.notify();
                        }
                    })),
            );
        let clipped = matches!(chip, ContextChip::File(file) if file.truncated)
            || preview.text.ends_with("\n...[truncated]");
        let meta = div()
            .flex()
            .items_center()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(tight)
            .child(
                div()
                    .id("ai.chip.preview.title")
                    .flex_1()
                    .min_w_0()
                    .max_h(metrics.caption_size() * 3.)
                    .overflow_hidden()
                    .whitespace_normal()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .tooltip(components::tooltip(detail.clone()))
                    .child(components::line_text(detail)),
            )
            .when(clipped, |row| {
                row.child(components::chip(ux.chip_clipped, Tone::Warning, metrics).flex_none())
            });
        let body = if let Some(image) = &summary.image {
            div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(height)
                .overflow_hidden()
                .child(
                    gpui::img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
        } else if is_image || preview.text.is_empty() {
            div()
                .w_full()
                .py(pad)
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(if is_image {
                    ux.chip_unavailable
                } else {
                    ux.chip_empty
                })
        } else {
            let scroll = panel.preview_scroll.clone();
            let keys = scroll.clone();
            div()
                .relative()
                .w_full()
                .min_w_0()
                .flex_none()
                .rounded(metrics.radius_small())
                .bg(theme::swatch(palette::SURFACE))
                .child(
                    div()
                        .id("ai.chip.preview.body")
                        .debug_selector(|| "ai.chip.preview.body".to_owned())
                        .focusable()
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.number_of_modifiers() == 0
                                && scrollbar::scroll_by_key(
                                    metrics.control_height(),
                                    &keys,
                                    &event.keystroke.key,
                                    window,
                                )
                            {
                                cx.stop_propagation();
                            }
                        }))
                        .track_scroll(&scroll)
                        .overflow_y_scroll()
                        .max_h(height)
                        .w_full()
                        .min_w_0()
                        .pl(tight)
                        .pr(pad)
                        .py(tight)
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .whitespace_normal()
                        .child(preview.text),
                )
                .child(scrollbar::bar("ai.chip.preview.scrollbar", scroll))
        };
        let card = div()
            .id("ai.chip.preview_card")
            .debug_selector(|| "ai.chip.preview_card".to_owned())
            .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                if !this.ai_panel.chip_scroll.bounds().contains(&event.position) {
                    this.ai_panel.set_preview_chip(None);
                    cx.notify();
                }
            }))
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(tight)
            .p(pad)
            .rounded(metrics.radius_medium())
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::OVERLAY))
            .elevation(Elevation::Overlay)
            .child(header)
            .child(meta)
            .child(body)
            .children(redaction);
        Some(self.ai_composer_layer(card, tight))
    }
}

#[cfg(test)]
impl ShelluneView {
    pub(crate) fn ai_preview_scroll_for_test(&self) -> gpui::ScrollHandle {
        self.ai_panel.preview_scroll.clone()
    }
}
