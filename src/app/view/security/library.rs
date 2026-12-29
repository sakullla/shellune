//! The vault's one list of keys and shared passwords.
use super::catalog::{Entry, Matches, Visible};
use super::commands::Tool;
use super::*;
use crate::app::icons;
use crate::app::view::home::{entry_columns, entry_line, entry_list_frame, entry_menu_position};
use crate::app::view::shell::{PickerItem, PickerKind};
use gpui::{Pixels, Point, ScrollStrategy};

const MIN_LIST_HEIGHT: f32 = 260.0;
/// The same with a record's details beside the list. Both scroll on their own, and the
/// commands under the details stay in view in the shortest window.
const MIN_DETAIL_HEIGHT: f32 = 200.0;
const SEARCH_MIN_WIDTH: f32 = 196.0;
/// The line height of a record's name and facts, relative to their text.
const ROW_LINE_HEIGHT: f32 = 1.3;

impl ShelluneView {
    /// The height of one record, the same as a host's on the hosts page.
    pub(super) fn vault_row_height(&self) -> Pixels {
        let metrics = self.metrics();
        metrics
            .two_line_row_height()
            .max(metrics.scale(crate::app::view::HOST_AVATAR_SIZE) + metrics.space(spacing::NARROW))
    }

    /// How many records stand side by side: as many hosts as would, and one beside the card
    /// of an open record.
    pub(super) fn vault_columns(&self, cx: &gpui::App) -> usize {
        if self.vault_detail_drawn(cx) {
            1
        } else {
            entry_columns(self.home_records_width(), self.metrics())
        }
    }

    /// Where the keyboard opens the menu of the record at `place`.
    pub(super) fn vault_menu_position(&self, place: usize, cx: &gpui::App) -> Point<Pixels> {
        entry_menu_position(
            &self.security.list_scroll,
            place,
            self.vault_columns(cx),
            self.vault_row_height(),
            self.metrics(),
        )
    }

    /// Opens the menu of the button for a new record, for a capture.
    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_vault_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_picker(PickerKind::VaultNew, 3, window, cx);
    }

    /// The page's one button: a menu of what can be added to the vault.
    pub(super) fn vault_new(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let disabled = self.security.busy() || self.security.dialog.is_some();
        let choices = [
            (
                "security.action.new-password",
                strings.new_password,
                Icon::Lock,
                SecurityAction::NewCredential,
            ),
            (
                "security.action.generate",
                strings.generate_key,
                Icon::Key,
                SecurityAction::Generate,
            ),
            (
                "security.action.import",
                strings.import_key,
                Icon::Import,
                SecurityAction::Import,
            ),
        ];
        let items: Vec<_> = choices
            .iter()
            .map(|(selector, label, icon, action)| {
                let item = PickerItem::new(*selector, *label).icon(*icon);
                match action {
                    SecurityAction::NewCredential => item.detail(self.secondary_key_label("n")),
                    _ => item,
                }
            })
            .collect();
        let count = items.len();
        let button = components::icon_label_button(
            Icon::Plus,
            strings.new_record,
            Variant::Primary,
            metrics,
        )
        .id("security.new")
        .debug_selector(|| "security.new".to_owned());
        div()
            .relative()
            .flex_none()
            .child(if disabled {
                button.opacity(0.55)
            } else {
                button.on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_picker(PickerKind::VaultNew, count, window, cx);
                }))
            })
            .children(self.picker_popover(
                PickerKind::VaultNew,
                items,
                move |this, index, _window, cx| {
                    if let Some((.., action)) = choices.get(index) {
                        this.security_start(*action, cx);
                    }
                },
                cx,
            ))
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
                        components::compact_button("", Variant::Ghost, metrics)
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
                        Variant::Ghost,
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

    /// The record whose details stand beside the list, when the list shows it.
    fn vault_open_detail(&self, matches: &Matches) -> Option<SecurityRecord> {
        self.security
            .detail
            .filter(|detail| matches.rows.iter().any(|row| row.record == *detail))
    }

    /// The width of the card of the open record.
    fn vault_detail_width(&self) -> Pixels {
        let metrics = self.metrics();
        let page = self.home_records_width();
        (page * VAULT_DETAIL_SHARE)
            .max(metrics.scale(VAULT_DETAIL_WIDTH))
            .min(metrics.scale(VAULT_DETAIL_MAX_WIDTH))
            .min(page * VAULT_DETAIL_MAX_SHARE)
    }

    pub(super) fn vault_library(&self, mut page: Div, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let matches = self.vault_matches();
        let is_empty = self.security.catalog().is_empty();
        if !self.vault_search_drawn() {
            page = page.track_focus(&self.security.list_focus);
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
        let detail = self
            .vault_open_detail(&matches)
            .and_then(|record| self.security_detail(record, cx));
        let independent = self.home_vault_independent_split();
        let inspector = detail.is_some();
        let list = self.vault_list(matches.rows, inspector, cx);
        let mut split = div()
            .flex()
            .min_w_0()
            .w_full()
            // Room for the list's scrollbar between the two.
            .gap(metrics.space(spacing::WIDE))
            .debug_selector(|| "security.split".to_owned())
            .flex_1()
            .min_h(metrics.scale(if inspector {
                MIN_DETAIL_HEIGHT
            } else {
                MIN_LIST_HEIGHT
            }))
            .when(independent, |el| el.min_h_0())
            .child(list);
        if let Some(card) = detail {
            split = split.child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(self.vault_detail_width())
                    .h_full()
                    .min_h_0()
                    .min_w_0()
                    .when(independent, |el| el.pb(metrics.space(spacing::BASE)))
                    .child(card),
            );
        }
        page.child(split).children(self.vault_menu(cx))
    }

    fn vault_list(&self, rows: Vec<Visible>, inspector: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let weak = cx.entity().downgrade();
        let scroll = self.security.list_scroll.clone();
        let columns = if inspector { 1 } else { self.vault_columns(cx) };
        let height = self.vault_row_height();
        let lines = rows.len().div_ceil(columns);
        let list = gpui::uniform_list("security.entries", lines, move |range, _, app| {
            weak.update(app, |view, cx| {
                rows.chunks(columns)
                    .skip(range.start)
                    .take(range.len())
                    .map(|line| {
                        let cards: Vec<_> = line
                            .iter()
                            .filter_map(|row| {
                                let entry = view
                                    .security
                                    .catalog()
                                    .get(row.index)
                                    .filter(|entry| entry.record == row.record)?;
                                Some(view.vault_row(entry, row, inspector, cx).into_any_element())
                            })
                            .collect();
                        entry_line(cards, columns, height, metrics)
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
            .track_focus(&self.security.list_focus)
            .debug_selector(|| "security.list".to_owned())
            .child(
                entry_list_frame(metrics)
                    .flex_1()
                    .min_h_0()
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
            // The filter finds what nothing uses; a row has nothing to say about it.
            _ => String::new(),
        };
        // What the record is. The fingerprint of a key is in its detail; only a key that is
        // too short is named beside the name, in words.
        let meta = match &entry.algorithm {
            Some((algorithm, _)) => algorithm.clone(),
            None if entry.subtitle.is_empty() => strings.kind_credential.to_owned(),
            None => format!("{}  ·  {}", strings.kind_credential, entry.subtitle),
        };
        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // The two lines of one record sit closer to each other than to the next one's.
            .line_height(gpui::relative(ROW_LINE_HEIGHT))
            .gap(metrics.roomy(spacing::HALF, spacing::HAIRLINE));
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
        // What uses the record follows what it is; how many more do is in the tooltip too.
        let sub = if usage.is_empty() {
            meta.clone()
        } else {
            format!("{meta}  ·  {usage}")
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
        let created_line = copy::fill(strings.created, &[("date", &created)]);
        let hint = if usage.is_empty() {
            format!("{}\n{meta}\n{created_line}", entry.name)
        } else {
            format!("{}\n{meta}\n{usage} · {created_line}", entry.name)
        };
        let state = if cursor {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        // The open record is told from the cursor's by its tint.
        let frame = if selected && !cursor {
            components::entry_card(ControlState::Hovered, metrics)
        } else {
            components::entry_card(state, metrics)
        };
        frame
            .when(selected, |row| {
                row.bg(theme::swatch_over(palette::ACCENT_TINT, palette::CARD))
            })
            .group(components::ROW_GROUP)
            .w_full()
            .h(self.vault_row_height())
            .id(SharedString::from(format!("security.record.{record:?}")))
            .debug_selector(move || format!("security.{kind}.{number}"))
            .cursor_pointer()
            .child(components::leading_icon(icon, highlight, metrics))
            .child(
                text.debug_selector(move || format!("security.{kind}.facts.{number}"))
                    .id("vault-facts")
                    .tooltip(components::tooltip(hint)),
            )
            .child(self.vault_row_actions(entry, number, inspector, created, cx))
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
        cx: &gpui::App,
    ) {
        if let Some(index) = cursor.and_then(|record| visible.iter().position(|r| *r == record)) {
            self.security
                .list_scroll
                .scroll_to_item(index / self.vault_columns(cx), ScrollStrategy::Center);
        }
    }
}
