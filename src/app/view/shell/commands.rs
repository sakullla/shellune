//! The command workspace and the two-line result shared with terminal quick pick.
mod editor;
use super::*;
use crate::app::scrollbar;
use crate::app::snippets::body_for_terminal;
use gpui::{StyledText, uniform_list};
use shellune_core::{Snippet, Template, TemplatePart};

use crate::app::view::snippet_use::command_row_height;

const MIN_LIBRARY_ROWS: usize = 6;
const MAX_LIBRARY_ROWS: usize = 7;
const WORKSPACE_RESERVED_HEIGHT: f32 = 244.;
/// Dialog chrome above and below the two columns.
const LIBRARY_CHROME_HEIGHT: f32 = 124.;
const CODE_LINE_HEIGHT: f32 = 22.0;
/// Columns lower than this drop the command while they ask whether to delete it: the
/// question and its answers must be seen whole, and the list still shows the command.
const SHORT_LIBRARY_HEIGHT: f32 = 340.;
/// A window narrower than this leaves the favourites filter its star alone.
const NARROW_LIBRARY_WIDTH: f32 = 860.;

impl ShelluneView {
    pub(super) fn clear_command_filters(&mut self, cx: &mut Context<Self>) {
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
        self.snippet_panel.expanded_filter = None;
        self.snippet_list_focus(cx);
        match self.snippets.toggle_favorite(id) {
            Ok(()) if self.snippet_panel.favorites_only && !self.snippets.favorite(id) => {
                self.snippet_panel.reset_preview();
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
        let row = command_row_height(metrics);
        row * (available / row).floor().max(1.).min(total as f32)
    }

    pub(super) fn command_workspace(
        &self,
        window: &Window,
        matches: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> (Div, Pixels) {
        let metrics = self.metrics();
        let ux = copy::ux_for(self.workspace.locale());
        let count = matches.len();
        let total = self.snippets.snippets().len();
        let selected = matches.get(self.snippet_panel.selected()).copied();
        // Size from the library, never from the changing number of matches.
        let visible = Self::command_list_height(
            metrics,
            total.clamp(MIN_LIBRARY_ROWS, MAX_LIBRARY_ROWS),
            window.viewport_size().height - metrics.scale(WORKSPACE_RESERVED_HEIGHT),
        );
        let row_gap = metrics.space(spacing::TIGHT);
        let height =
            visible + metrics.control_height() + metrics.compact_control_height() + row_gap * 3.;
        let search = div()
            .w_full()
            .h(metrics.control_height())
            .flex_none()
            .min_w_0()
            .debug_selector(|| "snippets.search".to_owned())
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.snippet_panel.expanded_filter = None;
                    view.snippet_panel.keep();
                    cx.notify();
                }),
            )
            .children(self.snippet_panel.search_field().cloned());
        let list = uniform_list(
            "snippets.list.scroll",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|pos| {
                        let index = matches[pos];
                        let snippet = &this.snippets.snippets()[index];
                        let id = snippet.id();
                        this.command_result(
                            snippet,
                            index,
                            Some(index) == selected,
                            false,
                            this.snippet_panel.query(),
                            None,
                        )
                        .on_click(cx.listener(
                            move |view, _event, _, cx| {
                                view.snippet_panel.keep();
                                view.snippet_panel.expanded_filter = None;
                                view.reveal_command(id, cx);
                                view.snippet_list_focus(cx);
                                cx.notify();
                            },
                        ))
                    })
                    .collect()
            }),
        )
        .h_full()
        .w_full()
        .track_scroll(self.snippet_panel.scroll().clone())
        .debug_selector(|| "snippets.list".to_owned());
        let list = div()
            .relative()
            .w_full()
            .h(visible)
            .flex_none()
            .when(count > 0, |list_area| {
                list_area.child(list).child(scrollbar::for_list(
                    "snippets.list.scrollbar",
                    self.snippet_panel.scroll(),
                ))
            })
            .when_some(self.snippet_panel.expanded_filter, |area, kind| {
                area.child(self.command_filter_menu(kind, cx))
            });
        let left = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(row_gap)
            .w(gpui::relative(0.39))
            .flex_none()
            .border_r_1()
            .border_color(theme::swatch(components::dialog_line()))
            .pr(metrics.roomy(spacing::BASE, spacing::WIDE))
            .child(search)
            .child(self.command_filters(window, cx))
            .child(list);
        let detail = match selected {
            Some(index) => {
                self.command_detail(index, height < metrics.scale(SHORT_LIBRARY_HEIGHT), cx)
            }
            None => div()
                .debug_selector(|| "snippets.search.empty".to_owned())
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .gap(metrics.space(spacing::SNUG))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(icons::icon(
                    Icon::Search,
                    metrics.title_size(),
                    theme::swatch(palette::TEXT_MUTED),
                ))
                .child(ux.snippet_search_empty)
                .child(self.text_button(
                    "snippets.reset".into(),
                    copy::snippet_vars_for(self.workspace.locale()).reset_all,
                    Variant::Secondary,
                    cx,
                    Self::clear_command_filters,
                )),
        };
        let area = div()
            .flex()
            .w_full()
            .h(height)
            // The body clips at its edge: room for the glow of the focused search field.
            .pt(row_gap)
            .min_w_0()
            .flex_none()
            .gap(metrics.roomy(spacing::BASE, spacing::WIDE))
            .child(left)
            .child(detail);
        let top = ((window.viewport_size().height - height - metrics.scale(LIBRARY_CHROME_HEIGHT))
            / 2.)
            .max(metrics.space(spacing::BASE));
        (area, top)
    }

    fn command_filters(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let only = self.snippet_panel.favorites_only;
        let icon = if only { Icon::StarFilled } else { Icon::Star };
        let labelled = self.snippets.tags().is_empty() && self.snippets.folders().is_empty();
        let toggle = |this: &mut Self, cx: &mut Context<Self>| {
            this.snippet_panel.favorites_only = !this.snippet_panel.favorites_only;
            this.snippet_panel.expanded_filter = None;
            this.snippet_panel.reset_selection();
            this.snippet_list_focus(cx);
            cx.notify();
        };
        let star =
            if labelled || window.viewport_size().width >= metrics.scale(NARROW_LIBRARY_WIDTH) {
                self.icon_text_button(
                    "snippets.favorites".into(),
                    icon,
                    strings.favorites_only,
                    Variant::Ghost,
                    cx,
                    toggle,
                )
            } else {
                self.row_icon_button(
                    "snippets.favorites".into(),
                    icon,
                    strings.favorites_only,
                    false,
                    cx,
                    toggle,
                )
            };
        let star = star
            .when(only, |b| {
                b.bg(theme::swatch(palette::ACCENT_TINT))
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            })
            .when(!only, |b| b.bg(theme::swatch(palette::SURFACE_SUNKEN)));
        let mut triggers = div()
            .flex()
            .items_center()
            .w_full()
            .h(metrics.compact_control_height())
            .gap(metrics.space(spacing::NARROW))
            .child(star);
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
            let focused = self.snippet_filter_focus(filter).is_focused(window);
            let expanded = self.snippet_panel.expanded_filter == Some(filter);
            let active = selected.is_some() || expanded;
            let label = selected.unwrap_or_else(|| all.to_owned());
            let text = theme::swatch(if active {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_SECONDARY
            });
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
                    .gap(metrics.space(spacing::HALF))
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_medium())
                    .cursor_pointer()
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::SURFACE_SUNKEN
                    }))
                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .when(focused, |b| {
                        b.border_1()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .tooltip(components::tooltip(SharedString::from(label.clone())))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(text)
                            .child(SharedString::from(label)),
                    )
                    .child(icons::icon(
                        if expanded {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        metrics.small_icon_size(),
                        text,
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_command_filter(filter, cx);
                        window.focus(this.snippet_filter_focus(filter));
                    })),
            );
        }
        triggers
    }

    pub(super) fn toggle_command_filter(&mut self, filter: SnippetFilter, cx: &mut Context<Self>) {
        let opening = self.snippet_panel.expanded_filter != Some(filter);
        self.snippet_panel.keep();
        self.snippet_panel.expanded_filter = opening.then_some(filter);
        if opening {
            let cursor = self.snippet_filter_index(filter);
            self.snippet_panel.filter_cursor = cursor;
            self.snippet_panel
                .filters_scroll
                .scroll_to_item_strict(cursor, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn command_filter_menu(
        &self,
        filter: SnippetFilter,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let (id, all) = match filter {
            SnippetFilter::Tag => ("snippets.tag", strings.filter_all_tags),
            SnippetFilter::Folder => ("snippets.folder", strings.filter_all_folders),
        };
        let current = self.snippet_filter_index(filter);
        let cursor = self.snippet_panel.filter_cursor;
        let count = self.snippet_filter_count(filter);
        let height = metrics.compact_control_height() * count.min(7) as f32;
        let scroll = &self.snippet_panel.filters_scroll;
        let items = uniform_list(
            SharedString::from(format!("{id}.options")),
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| {
                        let label = match i.checked_sub(1) {
                            None => all.to_owned(),
                            Some(n) => match filter {
                                SnippetFilter::Tag => format!("#{}", this.snippets.tags().get(n)?),
                                SnippetFilter::Folder => {
                                    this.snippets.folders().get(n)?.to_canonical()
                                }
                            },
                        };
                        let selector = format!(
                            "{}.{}",
                            id,
                            i.checked_sub(1)
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "all".into())
                        );
                        Some(
                            components::compact_row_frame(
                                if cursor == i {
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
                                    .flex_1()
                                    .truncate()
                                    .min_w_0()
                                    .child(SharedString::from(label.clone())),
                            )
                            .when(current == i, |row| {
                                row.child(icons::icon(
                                    Icon::Check,
                                    metrics.small_icon_size(),
                                    theme::swatch(palette::ACCENT),
                                ))
                            })
                            .tooltip(components::tooltip(SharedString::from(label)))
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.set_snippet_filter_index(filter, i);
                                    view.snippet_panel.expanded_filter = None;
                                    view.snippet_list_focus(cx);
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .collect()
            }),
        )
        .h(height)
        .w_full()
        .track_scroll(scroll.clone());
        components::popover_surface()
            .absolute()
            .w_full()
            .top_0()
            .left_0()
            .occlude()
            .p(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(height)
                    .child(items)
                    .child(scrollbar::for_list("snippets.filters.scroll", scroll)),
            )
    }

    /// One command of a list. `keys` ends its tooltip with what the keys do to it.
    pub(in crate::app::view) fn command_result(
        &self,
        snippet: &Snippet,
        index: usize,
        selected: bool,
        picker: bool,
        query: &str,
        keys: Option<&str>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let selector = if picker {
            format!("snippet.picker.row.{index}")
        } else {
            format!("snippet.row.{index}")
        };
        let favorite = self.snippets.favorite(snippet.id());
        let lines = snippet.line_count();
        let preview = preview_line(snippet.body(), query);
        let meta = snippet
            .folder()
            .map(|f| f.to_canonical())
            .or_else(|| snippet.tags().first().map(|tag| format!("#{tag}")));
        let variables = crate::app::snippets::template_variables(snippet.body()).len();
        let shortcut_label = snippet.shortcut().map(|shortcut| {
            crate::app::keymap::keystroke_label(shortcut, crate::app::nav::Platform::current())
        });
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
                    .child(matching_text(snippet.name(), query)),
            )
            .child(div().flex_1())
            .children(meta.map(|path| {
                div()
                    .min_w_0()
                    .max_w(gpui::relative(0.32))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(path))
            }))
            .when_some(shortcut_label, |row, label| {
                row.child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("snippet.shortcut.{index}"))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::ACCENT))
                        .child(SharedString::from(label)),
                )
            })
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
        let tip = crate::app::snippets::command_tooltip(snippet, keys);
        components::list_row_frame(state, metrics)
            .h(command_row_height(metrics))
            .cursor_pointer()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .tooltip(components::multiline_tooltip(tip))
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
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::NARROW))
                            .w_full()
                            .child(
                                div()
                                    .truncate()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(terminal::monospace_family())
                                    .debug_selector(move || format!("snippet.preview.{index}"))
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(matching_text(&preview, query)),
                            )
                            .when(lines > 1, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(copy::fill(
                                            copy::ux_for(self.workspace.locale())
                                                .snippet_line_count,
                                            &[("count", &lines.to_string())],
                                        ))),
                                )
                            }),
                    ),
            )
    }

    /// `short` says the columns have no room for a whole command beside a question about it.
    fn command_detail(&self, index: usize, short: bool, cx: &mut Context<Self>) -> Div {
        let snippet = &self.snippets.snippets()[index];
        let id = snippet.id();
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let ux = copy::ux();
        let favorite = self.snippets.favorite(id);
        let shortcut_chip = snippet.shortcut().map(|shortcut| {
            crate::app::keymap::keystroke_label(shortcut, crate::app::nav::Platform::current())
        });
        let title = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .id("snippet.heading")
                    .tooltip(components::tooltip(SharedString::from(
                        snippet.name().to_owned(),
                    )))
                    .text_size(metrics.title_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(snippet.name().to_owned())),
            )
            .when_some(shortcut_chip, |title, label| {
                title.child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("snippet.detail.shortcut.{index}"))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::ACCENT))
                        .child(SharedString::from(label)),
                )
            })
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
                format!("{} (F2)", ux.snippet_edit),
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
                move |this, cx| this.duplicate_command(id, cx),
            ))
            .child(self.row_icon_button(
                format!("snippet.delete.{index}").into(),
                Icon::Trash,
                format!("{} (Del)", ux.snippet_delete),
                true,
                cx,
                move |this, cx| {
                    this.ask_command_delete(id, cx);
                    cx.notify();
                },
            ));
        let label_height = metrics.text_scale(components::CHIP_HEIGHT);
        let mut marks = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::HALF));
        if let Some(folder) = snippet.folder() {
            let chosen = folder.clone();
            marks = marks.child(
                div()
                    .id("snippet.detail.folder")
                    .h(label_height)
                    .max_w_full()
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
                        this.reveal_command(id, cx);
                        this.snippet_list_focus(cx);
                        cx.notify();
                    })),
            );
        }
        for (i, tag) in snippet.tags().iter().enumerate() {
            let chosen = tag.clone();
            marks = marks.child(
                components::tag(format!("#{tag}"), metrics)
                    .max_w_full()
                    .id(("snippet.detail.tag", i))
                    .debug_selector(move || format!("snippet.detail.tag.{i}"))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .tooltip(components::tooltip(SharedString::from(format!("#{tag}"))))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.snippet_panel.set_tag_filter(Some(chosen.clone()));
                        this.reveal_command(id, cx);
                        this.snippet_list_focus(cx);
                        cx.notify();
                    })),
            );
        }
        let labels = &self.snippet_panel.labels_scroll;
        let marks = div()
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .child(
                div()
                    .id(SharedString::from(format!("snippet.labels.{id}")))
                    .debug_selector(move || format!("snippet.marks.{index}"))
                    .max_h(if short {
                        label_height
                    } else {
                        label_height * 2. + metrics.space(spacing::HALF)
                    })
                    .pr(metrics.space(spacing::TIGHT))
                    .overflow_y_scroll()
                    .track_scroll(labels)
                    .child(marks),
            )
            .child(scrollbar::bar("snippet.detail.labels", labels.clone()));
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
        let copy_label = if variables.is_empty() {
            ux.snippet_copy
        } else {
            strings.template_copy
        };
        let copy_hint = if variables.is_empty() {
            ux.snippet_copy_hint
        } else {
            strings.template_copy_hint
        };
        let count = snippet.line_count();
        let line_count = if count == 1 && self.workspace.locale() == copy::Locale::English {
            "1 line".to_owned()
        } else {
            copy::fill(ux.snippet_line_count, &[("count", &count.to_string())])
        };
        let caption = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .child(components::section_label(ux.snippet_field_body, metrics))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("snippet.lines.{index}"))
                    .child(SharedString::from(line_count)),
            )
            .child(
                self.text_button(
                    format!("snippet.copy.{index}").into(),
                    copy_label,
                    Variant::Ghost,
                    cx,
                    move |this, cx| this.copy_snippet(id, cx),
                )
                .mr(-components::button_inset(
                    components::ButtonSize::Compact,
                    metrics,
                ))
                .tooltip(components::tooltip(copy_hint)),
            );
        let scroll = &self.snippet_panel.preview;
        let preview = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .rounded(metrics.radius_medium())
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::SNUG))
            .child(caption)
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("snippet.code.{id}")))
                            .debug_selector(|| "snippet.detail.code".to_owned())
                            .size_full()
                            .pr(metrics.space(spacing::TIGHT))
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .font_family(terminal::monospace_family())
                            .text_size(metrics.label_size())
                            .line_height(metrics.scale(CODE_LINE_HEIGHT))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(code),
                    )
                    .child(scrollbar::bar("snippet.detail.scroll", scroll.clone())),
            );
        let args = (!variables.is_empty()).then(|| {
            let names = variables
                .iter()
                .map(|var| var.name.as_str())
                .collect::<Vec<_>>()
                .join("  ·  ");
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(move || format!("snippet.variables.{index}"))
                .child(components::section_label(
                    if variables.len() == 1 && self.workspace.locale() == copy::Locale::English {
                        "1 variable".to_owned()
                    } else {
                        copy::fill(
                            strings.variables_chip,
                            &[("count", &variables.len().to_string())],
                        )
                    },
                    metrics,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(names)),
                )
        });
        let target = self.snippet_panel.target.as_ref();
        let unavailable = self.command_unavailable(target, cx);
        let broadcasting = target.is_some_and(|t| t.broadcast.is_some()) && unavailable.is_none();
        let destination = self.command_destination(target, cx);
        let color = theme::swatch(if broadcasting {
            palette::WARNING
        } else if unavailable.is_some() {
            palette::TEXT_MUTED
        } else {
            palette::TEXT_SECONDARY
        });
        let delivery = div()
            .flex()
            .flex_none()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::NARROW))
            .text_color(color)
            .text_size(metrics.caption_size())
            .debug_selector(|| "snippet.destination".to_owned())
            .child(icons::icon(
                if unavailable.is_some() {
                    Icon::Info
                } else if broadcasting {
                    Icon::Broadcast
                } else {
                    Icon::Terminal
                },
                metrics.small_icon_size(),
                color,
            ))
            .child(
                div()
                    .id("snippet.delivery.target")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(components::tooltip(SharedString::from(destination.clone())))
                    .child(SharedString::from(destination)),
            )
            .when(
                snippet.send_mode() == shellune_core::SnippetSendMode::LineByLine && count > 1,
                |row| {
                    row.child(
                        div()
                            .flex_none()
                            .debug_selector(|| "snippet.line.delay".into())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(copy::fill(
                                strings.delivery_lines,
                                &[("ms", &snippet.line_delay_ms().to_string())],
                            ))),
                    )
                },
            );
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.roomy(spacing::HALF, spacing::TIGHT));
        let platform = crate::app::nav::Platform::current();
        let run_key = crate::app::keymap::keystroke_label(
            &format!("{}-enter", platform.keystroke_modifier()),
            platform,
        );
        let actions = [false, true]
            .into_iter()
            .fold(actions, |actions, run| {
                let label = match (run, !variables.is_empty()) {
                    (true, true) => strings.resolve_run,
                    (false, true) => strings.resolve_insert,
                    (true, false) => strings.review_run,
                    (false, false)
                        if shellune_terminal::paste_needs_confirmation(body_for_terminal(
                            snippet.body(),
                        )) =>
                    {
                        strings.review_insert
                    }
                    _ => ux.snippet_insert,
                };
                let (key, variant, hint) = if run {
                    (
                        "run",
                        Variant::Ghost,
                        format!("{} ({run_key})", ux.snippet_run_hint),
                    )
                } else {
                    (
                        "insert",
                        Variant::Primary,
                        format!("{} (Enter)", ux.snippet_fill_hint),
                    )
                };
                let button_id = format!("snippet.{key}.{index}");
                let button = if let Some(reason) = unavailable {
                    components::compact_button_with_state(
                        label,
                        variant,
                        components::ControlState::Disabled,
                        metrics,
                    )
                    .id(SharedString::from(button_id.clone()))
                    .debug_selector(move || button_id.clone())
                    .tooltip(components::tooltip(reason))
                } else {
                    self.text_button(button_id.into(), label, variant, cx, move |view, cx| {
                        view.use_snippet(id, run, cx)
                    })
                    .tooltip(components::tooltip(hint))
                };
                actions.child(button)
            })
            .child(div().flex_1())
            .child(
                self.icon_text_button(
                    format!("snippet.batch.{index}").into(),
                    Icon::Layers,
                    strings.fill_batch,
                    Variant::Ghost,
                    cx,
                    move |this, cx| this.draft_batch_from_command(id, cx),
                )
                .mr(-components::button_inset(
                    components::ButtonSize::Compact,
                    metrics,
                ))
                .tooltip(components::tooltip(strings.fill_batch_hint)),
            );
        let question = self.snippet_delete_question(id, cx);
        let whole = !short || question.is_none();
        let bottom = question.unwrap_or_else(|| {
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap(metrics.space(spacing::SNUG))
                .child(delivery)
                .child(actions)
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "snippet.detail".to_owned())
            .child(title)
            .when(
                whole && (snippet.folder().is_some() || !snippet.tags().is_empty()),
                |detail| detail.child(marks),
            )
            // The command marks its own variables; where it is short of room it takes theirs.
            .when(whole, |detail| {
                detail.child(preview).children(args.filter(|_| !short))
            })
            .child(bottom)
    }
}

/// Prefer the line that matched the search. A flattened script loses line
/// boundaries and exposes escape notation that isn't in the original text.
fn preview_line(body: &str, query: &str) -> String {
    let query = query.to_lowercase();
    let mut lines = body
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let matches = |line: &str| {
        let text = line.to_lowercase();
        query.split_whitespace().any(|word| text.contains(word))
    };
    let line = if query.trim().is_empty() || matches(first) {
        first
    } else {
        lines.find(|line| matches(line)).unwrap_or(first)
    };
    // Only the visible prefix is laid out in the result row.
    line.chars()
        .take(128)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn matching_text(text: &str, query: &str) -> StyledText {
    let ranges = if query.trim().is_empty() {
        Vec::new()
    } else {
        let lower = text.to_lowercase();
        let matches = query
            .split_whitespace()
            .filter(|word| lower.contains(&word.to_lowercase()))
            .collect::<Vec<_>>()
            .join(" ");
        crate::app::palette::highlights(text, &matches)
    };
    components::highlighted_text(SharedString::from(text.to_owned()), ranges)
}
