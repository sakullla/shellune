//! The command workspace and the two-line result shared with terminal quick pick.
use super::*;
use crate::app::scrollbar;
use crate::app::snippets::body_preview;
use gpui::{StyledText, uniform_list};
use shellune_core::{Snippet, Template, TemplatePart};

use crate::app::view::snippet_use::COMMAND_ROW_HEIGHT;

const SPLIT_MIN_WIDTH: f32 = 706.0;
const FULL_SIDEBAR_MIN_WIDTH: f32 = 840.0;
const WORKSPACE_RESERVED_HEIGHT: f32 = 252.0;
const CONTENT_MIN_HEIGHT: f32 = 158.0;
const CONTENT_MAX_HEIGHT: f32 = 414.0;
const CODE_MIN_HEIGHT: f32 = 52.0;
const CODE_LINE_HEIGHT: f32 = 22.0;

impl ShelluneView {
    fn clear_command_filters(&mut self, cx: &mut Context<Self>) {
        self.snippet_panel.set_tag_filter(None);
        self.snippet_panel.set_folder_filter(None);
        self.snippet_panel.favorites_only = false;
        self.snippet_panel.expanded_filter = None;
        self.snippet_panel.set_query("");
        self.snippet_panel.reset_selection();
        if let Some(field) = self.snippet_panel.search_field() {
            field.update(cx, |field, cx| field.set_text("", cx));
        }
        self.snippet_list_focus(cx);
        cx.notify();
    }

    /// Preserve identity across edits, moves and changes in favorite rank.
    pub(super) fn reveal_command(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        let mut matches = self.snippet_panel.results(&self.snippets);
        if !matches
            .iter()
            .any(|&i| self.snippets.snippets()[i].id() == id)
        {
            self.clear_command_filters(cx);
            matches = self.snippet_panel.results(&self.snippets);
        }
        if let Some(pos) = matches
            .iter()
            .position(|&i| self.snippets.snippets()[i].id() == id)
        {
            self.snippet_panel.select(pos, matches.len());
            self.snippet_panel.scroll_to_selected();
        }
    }

    fn toggle_command_favorite(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        // Removing a favorite may replace the visible command at the same index.
        self.snippet_panel.keep();
        match self.snippets.toggle_favorite(id) {
            Ok(()) if self.snippet_panel.favorites_only && !self.snippets.favorite(id) => {
                let count = self.snippet_panel.results(&self.snippets).len();
                self.snippet_panel
                    .select(self.snippet_panel.selected(), count);
                self.snippet_panel.scroll_to_selected();
            }
            Ok(()) => self.reveal_command(id, cx),
            Err(error) => {
                self.toast(
                    Tone::Danger,
                    copy::ux()
                        .snippet_save_failed_detail
                        .replace("{reason}", &error),
                    None,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Keep the search field stationary when narrowing the results and avoid
    /// cutting the final visible row in half.
    pub(in crate::app::view) fn command_list_height(
        metrics: theme::Metrics,
        total: usize,
        available: Pixels,
    ) -> Pixels {
        let row = metrics.scale(COMMAND_ROW_HEIGHT);
        row * (available / row).floor().max(1.).min(total as f32)
    }

    pub(super) fn command_workspace(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let viewport = window.viewport_size();
        let side_by_side = viewport.width >= metrics.scale(SPLIT_MIN_WIDTH);
        let height = (viewport.height - metrics.scale(WORKSPACE_RESERVED_HEIGHT)).clamp(
            metrics.scale(CONTENT_MIN_HEIGHT),
            metrics.scale(CONTENT_MAX_HEIGHT),
        );
        let matches = self.snippet_panel.results(&self.snippets);
        let count = matches.len();
        let total = self.snippets.snippets().len();
        let selected = matches.get(self.snippet_panel.selected()).copied();
        let visible = Self::command_list_height(metrics, total, height);
        let search = div()
            .w_full()
            .min_w_0()
            .debug_selector(|| "snippets.search".to_owned())
            .children(self.snippet_panel.search_field().cloned());
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(SharedString::from(copy::fill(
                ux.snippet_count,
                &[("count", &total.to_string())],
            )))
            .when(count != total, |header| {
                header.child(SharedString::from(format!("{count} / {total}")))
            });
        let list = if count == 0 {
            div()
                .debug_selector(|| "snippets.search.empty".to_owned())
                .h(visible.max(metrics.scale(COMMAND_ROW_HEIGHT * 2.0)))
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(ux.snippet_search_empty)
                .child(self.text_button(
                    "snippets.reset".into(),
                    ux.batch_clear_filters,
                    Variant::Secondary,
                    cx,
                    Self::clear_command_filters,
                ))
        } else {
            let list = uniform_list(
                "snippets.list.scroll",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|pos| {
                            let index = matches[pos];
                            let snippet = &this.snippets.snippets()[index];
                            let id = snippet.id();
                            this.command_result(snippet, index, Some(index) == selected, false)
                                .on_click(cx.listener(move |view, _event, _, cx| {
                                    view.snippet_panel.keep();
                                    view.reveal_command(id, cx);
                                    view.snippet_list_focus(cx);
                                    cx.notify();
                                }))
                        })
                        .collect()
                }),
            )
            .h_full()
            .w_full()
            .track_scroll(self.snippet_panel.scroll().clone())
            .debug_selector(|| "snippets.list".to_owned());
            div()
                .relative()
                .w_full()
                .h(visible)
                .flex_none()
                .child(list)
                .child(scrollbar::for_list(
                    "snippets.list.scrollbar",
                    self.snippet_panel.scroll(),
                ))
        };
        let small = viewport.width < metrics.scale(FULL_SIDEBAR_MIN_WIDTH);
        let left = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .when(side_by_side, |left| {
                left.w(metrics.scale(if small { 280.0 } else { 346.0 }))
                    .flex_none()
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .pr(metrics.scale(spacing::BASE))
            })
            .when(!side_by_side, |left| left.w_full())
            .child(search)
            .child(self.command_filters(window, cx))
            .child(header)
            .child(list);
        div()
            .flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap(metrics.scale(spacing::BASE))
            .when(!side_by_side, |area| area.flex_col())
            .child(left)
            .children(selected.map(|index| self.command_detail(index, height, cx)))
    }

    fn command_filters(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let only = self.snippet_panel.favorites_only;
        let star = self
            .row_icon_button(
                "snippets.favorites".into(),
                if only { Icon::StarFilled } else { Icon::Star },
                strings.favorites_only,
                false,
                cx,
                |this, cx| {
                    this.snippet_panel.favorites_only = !this.snippet_panel.favorites_only;
                    this.snippet_panel.reset_selection();
                    cx.notify();
                },
            )
            .when(only, |b| b.bg(theme::swatch(palette::ACCENT_TINT)));
        let mut triggers = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .child(star);
        let mut options = None;
        for filter in [SnippetFilter::Tag, SnippetFilter::Folder] {
            let (id, all, selected) = match filter {
                SnippetFilter::Tag if !self.snippets.tags().is_empty() => (
                    "snippets.tags",
                    strings.filter_all_tags,
                    self.snippet_panel.tag_filter().map(|t| format!("#{t}")),
                ),
                SnippetFilter::Folder if !self.snippets.folders().is_empty() => (
                    "snippets.folders",
                    strings.filter_all_folders,
                    self.snippet_panel.folder_filter().map(|f| f.to_canonical()),
                ),
                _ => continue,
            };
            let keyed = self.snippet_filter_focus(filter).is_focused(window);
            let expanded = self.snippet_panel.expanded_filter == Some(filter);
            let label = selected.clone().unwrap_or_else(|| all.to_owned());
            triggers = triggers.child(
                div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .track_focus(self.snippet_filter_focus(filter))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::HALF))
                    .h(metrics.compact_control_height())
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .bg(theme::swatch(if selected.is_some() || expanded {
                        palette::ACCENT_TINT
                    } else {
                        palette::SURFACE_SUNKEN
                    }))
                    .when(keyed, |b| {
                        b.border_2()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .tooltip(components::tooltip(SharedString::from(label.clone())))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(label)),
                    )
                    .child(icons::icon(
                        if expanded {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.snippet_panel.expanded_filter = (!expanded).then_some(filter);
                        window.focus(this.snippet_filter_focus(filter));
                        cx.notify();
                    })),
            );
            if expanded {
                let labels: Vec<String> = match filter {
                    SnippetFilter::Tag => self
                        .snippets
                        .tags()
                        .iter()
                        .map(|tag| format!("#{tag}"))
                        .collect(),
                    SnippetFilter::Folder => self
                        .snippets
                        .folders()
                        .iter()
                        .map(|f| f.to_canonical())
                        .collect(),
                };
                let current = self.snippet_filter_index(filter);
                let height = metrics.compact_control_height() * (labels.len() + 1).min(5) as f32;
                options = Some(
                    uniform_list(
                        SharedString::from(format!("{id}.options")),
                        labels.len() + 1,
                        cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|i| {
                                    let label = if i == 0 { all } else { labels[i - 1].as_str() };
                                    let selector = match filter {
                                        SnippetFilter::Tag => "snippets.tag",
                                        SnippetFilter::Folder => "snippets.folder",
                                    };
                                    let selector = format!(
                                        "{}.{}",
                                        selector,
                                        i.checked_sub(1)
                                            .map(|n| n.to_string())
                                            .unwrap_or_else(|| "all".into())
                                    );
                                    components::compact_row_frame(
                                        if current == i {
                                            components::ControlState::Selected
                                        } else {
                                            components::ControlState::Resting
                                        },
                                        false,
                                        metrics,
                                    )
                                    .id(SharedString::from(selector.clone()))
                                    .debug_selector(move || selector.clone())
                                    .h(metrics.compact_control_height())
                                    .text_size(metrics.caption_size())
                                    .child(
                                        div()
                                            .truncate()
                                            .min_w_0()
                                            .child(SharedString::from(label.to_owned())),
                                    )
                                    .tooltip(components::tooltip(SharedString::from(
                                        label.to_owned(),
                                    )))
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.set_snippet_filter_index(filter, i);
                                            view.snippet_panel.expanded_filter = None;
                                            view.snippet_list_focus(cx);
                                            cx.notify();
                                        },
                                    ))
                                })
                                .collect()
                        }),
                    )
                    .h(height)
                    .w_full(),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .child(triggers)
            .children(options)
    }

    /// A bounded result height is shared by the manager and quick picker so
    /// long paths or many tags never change scroll geometry.
    pub(in crate::app::view) fn command_result(
        &self,
        snippet: &Snippet,
        index: usize,
        selected: bool,
        picker: bool,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let selector = if picker {
            format!("snippet.picker.row.{index}")
        } else {
            format!("snippet.row.{index}")
        };
        let favorite = self.snippets.favorite(snippet.id());
        let meta = snippet
            .folder()
            .map(|f| f.to_canonical())
            .or_else(|| snippet.tags().first().map(|tag| format!("#{tag}")));
        let variables = crate::app::snippets::template_variables(snippet.body()).len();
        let name = div()
            .flex()
            .w_full()
            .items_center()
            .gap(metrics.scale(spacing::NARROW))
            .when(favorite, |row| {
                row.child(icons::icon(
                    Icon::StarFilled,
                    metrics.small_icon_size(),
                    theme::swatch(palette::ACCENT),
                ))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(snippet.name().to_owned())),
            )
            .child(div().flex_1())
            .children(meta.map(|path| {
                div()
                    .min_w_0()
                    .max_w(metrics.scale(if picker { 210.0 } else { 106.0 }))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(path))
            }))
            .when(variables > 0, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::ACCENT))
                        .child(SharedString::from(format!("{{{variables}}}"))),
                )
            });
        let state = if selected {
            components::ControlState::Selected
        } else {
            components::ControlState::Resting
        };
        components::list_row_frame(state, metrics)
            .h(metrics.scale(COMMAND_ROW_HEIGHT))
            .cursor_pointer()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(SharedString::from(format!(
                "{}  {}",
                snippet.name(),
                snippet
                    .folder()
                    .map(|f| f.to_canonical())
                    .unwrap_or_default()
            ))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(name)
                    .child(
                        div()
                            .truncate()
                            .w_full()
                            .font_family(terminal::monospace_family())
                            .debug_selector(move || format!("snippet.preview.{index}"))
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(body_preview(snippet.body(), 112))),
                    ),
            )
    }

    fn command_detail(&self, index: usize, height: Pixels, cx: &mut Context<Self>) -> Div {
        let snippet = &self.snippets.snippets()[index];
        let id = snippet.id();
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let ux = copy::ux();
        let favorite = self.snippets.favorite(id);
        let title = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.scale(spacing::HALF))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(metrics.heading_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(snippet.name().to_owned())),
            )
            .child(self.row_icon_button(
                format!("snippet.favorite.{index}").into(),
                if favorite {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                if favorite {
                    strings.favorite_remove
                } else {
                    strings.favorite_add
                },
                false,
                cx,
                move |this, cx| this.toggle_command_favorite(id, cx),
            ))
            .child(self.row_icon_button(
                format!("snippet.edit.{index}").into(),
                Icon::Pencil,
                ux.snippet_edit,
                false,
                cx,
                move |this, cx| this.open_snippet_editor(Some(id), cx),
            ))
            .child(self.row_icon_button(
                format!("snippet.duplicate.{index}").into(),
                Icon::Copy,
                strings.duplicate,
                false,
                cx,
                move |this, cx| {
                    this.open_snippet_editor(Some(id), cx);
                    if let Some(editor) = this.snippet_panel.editor_mut() {
                        editor.id = None;
                    }
                },
            ))
            .child(self.row_icon_button(
                format!("snippet.delete.{index}").into(),
                Icon::Trash,
                ux.snippet_delete,
                true,
                cx,
                move |this, cx| {
                    this.snippet_panel.ask_delete(id);
                    cx.notify();
                },
            ));
        let mut marks = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(move || format!("snippet.marks.{index}"));
        if let Some(folder) = snippet.folder() {
            let chosen = folder.clone();
            marks = marks.child(
                div()
                    .id("snippet.detail.folder")
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(icons::icon(
                        Icon::Folder,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(folder.to_canonical())),
                    )
                    .tooltip(components::tooltip(SharedString::from(
                        folder.to_canonical(),
                    )))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.snippet_panel.set_folder_filter(Some(chosen.clone()));
                        cx.notify();
                    })),
            );
        }
        for (i, tag) in snippet.tags().iter().enumerate() {
            let chosen = tag.clone();
            marks = marks.child(
                components::chip(format!("#{tag}"), Tone::Accent, metrics)
                    .id(("snippet.detail.tag", i))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.snippet_panel.set_tag_filter(Some(chosen.clone()));
                        cx.notify();
                    })),
            );
        }
        let template = Template::parse_lenient(snippet.body());
        let variables = template.variables();
        let highlights = template.parts().iter().filter_map(|part| {
            if let TemplatePart::Variable { range, .. } = part {
                Some((
                    range.clone(),
                    gpui::HighlightStyle {
                        color: Some(theme::swatch(palette::ACCENT).into()),
                        font_weight: Some(FontWeight::MEDIUM),
                        ..Default::default()
                    },
                ))
            } else {
                None
            }
        });
        let code = StyledText::new(SharedString::from(snippet.body().to_owned()))
            .with_highlights(highlights);
        let caption = div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .child(components::section_label(ux.snippet_field_body, metrics))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::NARROW))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(move || format!("snippet.lines.{index}"))
                            .child(SharedString::from(copy::fill(
                                ux.snippet_line_count,
                                &[("count", &snippet.line_count().to_string())],
                            ))),
                    )
                    .child(
                        self.text_button(
                            format!("snippet.copy.{index}").into(),
                            ux.snippet_copy,
                            Variant::Ghost,
                            cx,
                            move |this, cx| this.copy_snippet(id, cx),
                        )
                        .tooltip(components::tooltip(ux.snippet_copy_hint)),
                    ),
            );
        let preview = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .rounded(px(radius::MEDIUM))
            .p(metrics.scale(spacing::SNUG))
            .child(caption)
            .child(
                div()
                    .id(SharedString::from(format!("snippet.code.{id}")))
                    .debug_selector(|| "snippet.detail.code".to_owned())
                    .min_h(metrics.scale(CODE_MIN_HEIGHT))
                    .max_h(height * 0.53)
                    .overflow_scroll()
                    .font_family(terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .line_height(metrics.scale(CODE_LINE_HEIGHT))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(code),
            );
        let args = (!variables.is_empty()).then(|| {
            let names = variables
                .iter()
                .map(|var| var.name.as_str())
                .collect::<Vec<_>>()
                .join("  ·  ");
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(move || format!("snippet.variables.{index}"))
                .child(components::section_label(
                    copy::fill(
                        strings.variables_chip,
                        &[("count", &variables.len().to_string())],
                    ),
                    metrics,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(names)),
                )
        });
        let actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                self.text_button(
                    format!("snippet.insert.{index}").into(),
                    ux.snippet_insert,
                    Variant::Primary,
                    cx,
                    move |this, cx| this.use_snippet(id, false, cx),
                )
                .tooltip(components::tooltip(ux.snippet_fill_hint)),
            )
            .child(
                self.icon_text_button(
                    format!("snippet.run.{index}").into(),
                    Icon::Play,
                    ux.snippet_run,
                    Variant::Secondary,
                    cx,
                    move |this, cx| this.use_snippet(id, true, cx),
                )
                .tooltip(components::tooltip(ux.snippet_run_hint)),
            )
            .child(
                self.icon_text_button(
                    format!("snippet.batch.{index}").into(),
                    Icon::Layers,
                    strings.fill_batch,
                    Variant::Ghost,
                    cx,
                    move |this, cx| this.draft_batch_from_command(id, cx),
                )
                .tooltip(components::tooltip(strings.fill_batch_hint)),
            );
        let destination = div()
            .min_w_0()
            .truncate()
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .text_size(metrics.caption_size())
            .child(SharedString::from(self.command_destination(cx)));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .debug_selector(|| "snippet.detail".to_owned())
            .child(title)
            .when(
                snippet.folder().is_some() || !snippet.tags().is_empty(),
                |detail| detail.child(marks),
            )
            .child(preview)
            .children(args)
            .child(self.snippet_delete_question(id, cx).unwrap_or(actions))
            .child(destination)
    }

    pub(in crate::app::view) fn command_destination(&self, cx: &App) -> String {
        let strings = copy::snippet_vars_for(self.workspace.locale());
        if self.shows_terminal(self.workspace.destination())
            && let Some(session) = self.active.and_then(|id| self.workspace.session(id))
        {
            let label = if self
                .active_pane()
                .is_some_and(|p| p.read(cx).is_broadcasting())
            {
                strings.broadcast_destination
            } else {
                strings.destination
            };
            format!("{label} · {}", session.title())
        } else {
            copy::ux().snippet_no_terminal.to_owned()
        }
    }
}
