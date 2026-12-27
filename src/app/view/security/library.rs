//! Keys and shared passwords use the same library on Home and in Settings.
use super::catalog::{Entry, Matches, Visible};
use super::commands::Tool;
use super::*;
use crate::app::icons;
use crate::app::view::shell::{PickerItem, PickerKind};
use gpui::{Pixels, ScrollStrategy};

const MIN_LIST_HEIGHT: f32 = 260.0;
const SEARCH_MIN_WIDTH: f32 = 196.0;
const USAGE_WIDTH: f32 = 157.0;
const DATE_WIDTH: f32 = 88.0;
/// The line height of a record's name and facts, relative to their text.
const ROW_LINE_HEIGHT: f32 = 1.3;

impl ShelluneView {
    /// The height of one record, the same as a host's on the hosts page.
    pub(super) fn vault_row_height(&self) -> Pixels {
        let metrics = self.metrics();
        metrics
            .list_row_min_height()
            .max(metrics.control_height() + metrics.space(spacing::NARROW))
    }

    pub(super) fn vault_actions(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let disabled = self.security.busy() || self.security.dialog.is_some();
        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "security.actions".to_owned());
        for (selector, label, icon, action, variant) in [
            (
                "security.action.import",
                strings.import_key,
                Icon::Import,
                SecurityAction::Import,
                Variant::Ghost,
            ),
            (
                "security.action.generate",
                strings.generate_key,
                Icon::Key,
                SecurityAction::Generate,
                Variant::Secondary,
            ),
            (
                "security.action.new-password",
                strings.new_password,
                Icon::Plus,
                SecurityAction::NewCredential,
                Variant::Primary,
            ),
        ] {
            let button =
                components::icon_label_button(icon, label.trim_end_matches('…'), variant, metrics)
                    .id(selector)
                    .debug_selector(move || selector.to_owned());
            actions = actions.child(if disabled {
                button.opacity(0.55)
            } else {
                button.on_click(cx.listener(move |this, _, _, cx| this.security_start(action, cx)))
            });
        }
        actions
    }

    /// The search and, behind one icon, the filter. A filter in force names itself and is
    /// dropped by a press, and what needs attention is said without opening the menu.
    fn vault_search_bar(&self, found: &Matches, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let filter = self.security.filter;
        let mut bar = div()
            .flex()
            .flex_none()
            .w_full()
            .items_center()
            .min_w_0()
            .flex_wrap()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(metrics.scale(SEARCH_MIN_WIDTH))
                    .id("security.search.help")
                    .tooltip(components::tooltip(strings.search_help))
                    .debug_selector(|| "security.search".to_owned())
                    .child(self.security.search.clone()),
            );
        for tool in self.vault_tools() {
            let stop = &self.security.tool_focus[tool as usize];
            bar = bar.child(match tool {
                Tool::Attention => {
                    let label = copy::fill(
                        strings.filter_attention_count,
                        &[("count", &self.vault_attention_count().to_string())],
                    );
                    components::tab_button(
                        components::compact_button("", Variant::Secondary, metrics)
                            .child(icons::icon(
                                components::tone_icon(Tone::Warning),
                                metrics.small_icon_size(),
                                Tone::Warning.text(),
                            ))
                            .child(label)
                            .id("security.attention"),
                    )
                    .track_focus(stop)
                    .debug_selector(|| "security.attention".to_owned())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.security
                            .search
                            .update(cx, |field, cx| field.set_text("", cx));
                        this.security_set_filter(SecurityFilter::Attention, cx);
                        window.focus(&this.security_search_focus(cx));
                    }))
                    .into_any_element()
                }
                Tool::Clear => components::tab_button(
                    components::compact_button(
                        format!("{} ×", filter.label(strings)),
                        Variant::Secondary,
                        metrics,
                    )
                    .id("security.filter.clear"),
                )
                .track_focus(stop)
                .debug_selector(|| "security.filter.clear".to_owned())
                .tooltip(components::tooltip(strings.show_all))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.security_set_filter(SecurityFilter::All, cx);
                    window.focus(&this.security_search_focus(cx));
                }))
                .into_any_element(),
                Tool::Filter => self.vault_filter(found, cx).into_any_element(),
            });
        }
        bar
    }

    /// The filter menu: every filter with how many of the found records it keeps.
    fn vault_filter(&self, found: &Matches, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let open = self.picker_is_open(PickerKind::VaultFilter);
        let items: Vec<_> = SecurityFilter::ALL
            .into_iter()
            .zip(found.counts)
            .map(|(filter, count)| {
                PickerItem::new(filter.selector(), filter.label(strings))
                    .detail(count.to_string())
                    .chosen(self.security.filter == filter)
            })
            .collect();
        let narrowed = self.security.filter != SecurityFilter::All;
        div()
            .relative()
            .flex_none()
            .child(
                components::tab_button(
                    components::toggle_icon_button(Icon::Filter, narrowed || open, metrics)
                        .id("security.filter"),
                )
                .track_focus(&self.security.tool_focus[Tool::Filter as usize])
                .debug_selector(|| "security.filter".to_owned())
                .when(!open, |button| {
                    button.tooltip(components::tooltip(copy::ux().home_filter))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    let count = SecurityFilter::ALL.len();
                    this.toggle_picker(PickerKind::VaultFilter, count, window, cx);
                })),
            )
            .children(self.picker_popover(
                PickerKind::VaultFilter,
                items,
                |this, index, window, cx| {
                    if let Some(filter) = SecurityFilter::ALL.get(index) {
                        this.security_set_filter(*filter, cx);
                    }
                    window.focus(&this.security_search_focus(cx));
                },
                cx,
            ))
    }

    fn vault_empty(&self, is_empty: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let filter = self.security.filter;
        let narrowed = !self.security.query.is_empty();
        let (icon, selector, title, body) = if narrowed {
            (Icon::Search, "security.no-match", strings.no_match, None)
        } else if is_empty {
            (
                Icon::Key,
                "security.keys.empty",
                strings.vault_empty,
                Some(strings.vault_get_started),
            )
        } else {
            match filter {
                SecurityFilter::Unused => (
                    Icon::Key,
                    "security.unused.empty",
                    strings.filter_unused,
                    Some(strings.empty_unused),
                ),
                SecurityFilter::Attention => (
                    Icon::Lock,
                    "security.attention.empty",
                    strings.filter_attention,
                    Some(strings.empty_attention),
                ),
                SecurityFilter::Credentials => (
                    Icon::Lock,
                    "security.credentials.empty",
                    strings.empty_credentials,
                    None,
                ),
                _ => (Icon::Key, "security.keys.empty", strings.empty_keys, None),
            }
        };
        let action = (narrowed || filter != SecurityFilter::All).then(|| {
            self.text_button(
                "security.reset".into(),
                strings.show_all,
                Variant::Secondary,
                cx,
                |view, cx| {
                    view.security
                        .search
                        .update(cx, |field, cx| field.set_text("", cx));
                    view.security_set_filter(SecurityFilter::All, cx);
                },
            )
            .into_any_element()
        });
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_center()
            .debug_selector(move || selector.to_owned())
            .child(components::empty_state(
                icon,
                title,
                body.map(SharedString::from),
                action,
                metrics,
            ))
    }

    pub(super) fn vault_library(
        &self,
        mut page: Div,
        in_home: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let matches = self.vault_matches();
        let is_empty = self.security.catalog().is_empty();
        if !self.vault_search_drawn() {
            page = page.track_focus(&self.security.list_focus);
        }
        if !in_home {
            page = page.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .mr(metrics.space(spacing::SNUG))
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(strings.secrets_hidden),
                    )
                    .child(self.vault_actions(cx)),
            );
        }
        if !is_empty || !self.security.query.is_empty() {
            page = page.child(self.vault_search_bar(&matches, cx));
        }
        if matches.rows.is_empty() {
            if is_empty && (self.security.open_problem.is_some() || self.security.warming) {
                return page;
            }
            return page.child(self.vault_empty(is_empty, cx));
        }
        let active = self
            .security
            .detail
            .filter(|d| matches.rows.iter().any(|r| r.record == *d));
        let detail = active.and_then(|record| self.security_detail(record, cx));
        let independent = in_home && self.home_vault_independent_split();
        let inspector = detail.is_some();
        let list = self.vault_list(matches.rows, inspector, cx);
        let mut split = div()
            .flex()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::BASE))
            .debug_selector(|| "security.split".to_owned())
            .flex_1()
            .min_h(metrics.scale(MIN_LIST_HEIGHT))
            .when(independent, |el| el.min_h_0().overflow_hidden())
            .child(list);
        if let Some(card) = detail {
            split = split.child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(metrics.scale(VAULT_DETAIL_WIDTH))
                    .max_w(gpui::relative(0.46))
                    .h_full()
                    .min_h_0()
                    .min_w_0()
                    .child(card),
            );
        }
        page.child(split)
            .children(self.vault_menu(cx))
            .when(!inspector && in_home, |el| {
                el.child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "security.secrets.hidden".to_owned())
                        .child(strings.secrets_hidden),
                )
            })
    }

    fn vault_list(&self, rows: Vec<Visible>, inspector: bool, cx: &mut Context<Self>) -> Div {
        let weak = cx.entity().downgrade();
        let scroll = self.security.list_scroll.clone();
        let list = gpui::uniform_list("security.entries", rows.len(), move |range, _, app| {
            weak.update(app, |view, cx| {
                range
                    .filter_map(|i| {
                        let row = rows.get(i)?;
                        let entry = view
                            .security
                            .catalog()
                            .get(row.index)
                            .filter(|entry| entry.record == row.record)?;
                        Some(view.vault_row(entry, row, inspector, cx))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .size_full()
        .track_scroll(scroll.clone());
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.security.list_focus)
            .debug_selector(|| "security.list".to_owned())
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .debug_selector(|| "security.list.scroll".to_owned())
                    .child(list)
                    .child(crate::app::scrollbar::for_list(
                        "security.list.scrollbar",
                        &scroll,
                    )),
            )
    }

    fn vault_row(
        &self,
        entry: &Entry,
        row: &Visible,
        inspector: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let record = entry.record;
        let selected = self.security.detail == Some(record);
        let cursor = self.security.cursor == Some(record);
        let query = &self.security.query;
        let (kind, icon, tone) = if entry.is_key() {
            ("key", Icon::Key, Tone::Accent)
        } else {
            ("credential", Icon::Lock, Tone::Neutral)
        };
        let number = row.number;
        let highlight = if entry.attention { Tone::Warning } else { tone };
        let usage = match (&row.example, row.hosts) {
            (Some(name), n) if n > 1 => format!("{name}  +{}", n - 1),
            (Some(name), _) => name.clone(),
            _ => strings.filter_unused.to_owned(),
        };
        // The kind of a key is one of its quiet facts; only one that is too short is named
        // beside the name, in words.
        let meta = match &entry.algorithm {
            Some((algorithm, _)) => format!("{algorithm}  ·  {}", entry.subtitle),
            None if entry.subtitle.is_empty() => strings.kind_credential.to_owned(),
            None => entry.subtitle.clone(),
        };
        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // The two lines of one record sit closer to each other than to the next one's.
            .line_height(gpui::relative(ROW_LINE_HEIGHT))
            .gap(metrics.space(spacing::HALF));
        let mut line = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.body_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(security_highlighted(&entry.name, query)),
            );
        if entry.attention {
            let label = if entry.is_key() {
                strings.legacy_chip
            } else {
                strings.weak_chip
            };
            line = line.child(components::chip_within(label, Tone::Warning, metrics));
        }
        let sub = if inspector && row.hosts > 0 {
            format!("{usage}  ·  {meta}")
        } else {
            meta.clone()
        };
        text = text.child(line).child(
            div()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(security_highlighted(&sub, query)),
        );
        let created = copy::relative_time(
            unix_of(entry.created),
            remote_now(),
            self.workspace.locale(),
        );
        let hint = format!(
            "{}\n{meta}\n{usage} · {}",
            entry.name,
            copy::fill(strings.created, &[("date", &created)])
        );
        let state = if cursor {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        components::list_row_frame(state, metrics)
            .when(selected, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
            .h(self.vault_row_height())
            .id(SharedString::from(format!("security.record.{record:?}")))
            .debug_selector(move || format!("security.{kind}.{number}"))
            .cursor_pointer()
            .child(components::leading_icon(icon, highlight, metrics))
            .child(text.id("vault-facts").tooltip(components::tooltip(hint)))
            .when(!inspector, |el| {
                el.child(
                    div()
                        .flex_none()
                        .w(metrics.scale(USAGE_WIDTH))
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(if row.hosts == 0 {
                            palette::TEXT_MUTED
                        } else {
                            palette::TEXT_SECONDARY
                        }))
                        .child(security_highlighted(&usage, query)),
                )
                .child(
                    div()
                        .flex_none()
                        .w(metrics.scale(DATE_WIDTH))
                        .truncate()
                        .text_right()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(created),
                )
            })
            .child(self.vault_row_actions(entry, number, inspector, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings_nav.clear_nav_focus();
                window.focus(&this.security.list_focus);
                this.security_pick(record, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_vault_menu(record, event.position, window, cx);
                }),
            )
    }

    pub(super) fn reveal_vault_row(
        &self,
        cursor: Option<SecurityRecord>,
        visible: &[SecurityRecord],
    ) {
        if let Some(index) = cursor.and_then(|record| visible.iter().position(|r| *r == record)) {
            self.security
                .list_scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }
}
