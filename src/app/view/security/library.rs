//! Keys and shared passwords use the same library on Home and in Settings.
use super::catalog::{Entry, Matches, Visible};
use super::*;
use gpui::ScrollStrategy;

pub(super) const ROW_HEIGHT: f32 = 64.0;
const MIN_LIST_HEIGHT: f32 = 260.0;
const SEARCH_MIN_WIDTH: f32 = 196.0;
const USAGE_WIDTH: f32 = 157.0;
const DATE_WIDTH: f32 = 115.0;
const ACTIONS_WIDTH: f32 = 100.0;

impl ShelluneView {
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

    fn vault_search_bar(&self, found: &Matches, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let mut filters = components::segmented(metrics)
            .flex_none()
            .debug_selector(|| "security.filter".to_owned());
        for (i, filter) in SecurityFilter::ALL.into_iter().enumerate() {
            let chosen = self.security.filter == filter;
            let selector = filter.selector();
            let count = found.counts[i];
            let label = format!("{}  {count}", filter.label(strings));
            filters = filters.child(
                components::segment(label, chosen, metrics)
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.security_set_filter(filter, cx)),
                    ),
            );
        }
        div()
            .flex()
            .flex_none()
            .w_full()
            .items_center()
            .min_w_0()
            .flex_wrap()
            .gap(metrics.space(spacing::SNUG))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(metrics.scale(SEARCH_MIN_WIDTH))
                    .id("security.search.help")
                    .tooltip(components::tooltip(strings.search_help))
                    .debug_selector(|| "security.search".to_owned())
                    .child(self.security.search.clone()),
            )
            .child(filters)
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
        page.child(split).when(!inspector, |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "security.detail.placeholder".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(strings.detail_select_hint),
                    )
                    .when(in_home, |el| {
                        el.child(
                            div()
                                .debug_selector(|| "security.secrets.hidden".to_owned())
                                .child(strings.secrets_hidden),
                        )
                    }),
            )
        })
    }

    fn vault_list(&self, rows: Vec<Visible>, inspector: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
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
        let pad = metrics.space(spacing::SNUG);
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
            .when(!inspector, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w_full()
                        .px(pad)
                        .gap(pad)
                        .pb(metrics.space(spacing::TIGHT))
                        .border_b_1()
                        .border_color(theme::swatch(palette::BORDER_SUBTLE))
                        .text_size(metrics.caption_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(div().flex_1().min_w_0().child(strings.vault_entry))
                        .child(
                            div()
                                .flex_none()
                                .w(metrics.scale(USAGE_WIDTH))
                                .child(strings.vault_usage),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(metrics.scale(DATE_WIDTH))
                                .child(strings.vault_created),
                        )
                        .child(div().flex_none().w(metrics.scale(ACTIONS_WIDTH))),
                )
            })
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
    ) -> Div {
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
        let meta = if entry.subtitle.is_empty() {
            strings.kind_credential
        } else {
            &entry.subtitle
        };
        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE));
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
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(security_highlighted(&entry.name, query)),
            );
        if let Some((label, tone)) = &entry.algorithm {
            line = line.child(
                div()
                    .flex_none()
                    .max_w(gpui::relative(0.44))
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(if *tone == Tone::Neutral {
                        theme::swatch(palette::TEXT_MUTED)
                    } else {
                        tone.text()
                    })
                    .child(label.clone()),
            );
        } else if entry.attention {
            line = line.child(components::chip_within(
                strings.weak_chip,
                Tone::Warning,
                metrics,
            ));
        }
        let sub = if inspector && row.hosts > 0 {
            format!("{usage}  ·  {meta}")
        } else {
            meta.to_owned()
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
        let pad = metrics.space(spacing::SNUG);
        div()
            .w_full()
            .min_w_0()
            .h(metrics.scale(ROW_HEIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .id(SharedString::from(format!("security.record.{record:?}")))
                    .debug_selector(move || format!("security.{kind}.{number}"))
                    .flex()
                    .size_full()
                    .items_center()
                    .gap(pad)
                    .px(pad)
                    .min_w_0()
                    .rounded(metrics.radius_medium())
                    .when(selected, |el| el.bg(theme::swatch(palette::ACCENT_TINT)))
                    .when(!selected, |el| {
                        el.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    })
                    .when(cursor && !selected, |el| {
                        el.bg(theme::swatch(palette::SURFACE_SELECTED))
                            .border_1()
                            .border_color(theme::swatch(palette::ACCENT))
                    })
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
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(created),
                        )
                    })
                    .child(self.vault_row_actions(entry, number, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.settings_nav.clear_nav_focus();
                        window.focus(&this.security.list_focus);
                        this.security_pick(record, cx);
                    })),
            )
    }

    fn vault_row_actions(&self, entry: &Entry, number: usize, cx: &mut Context<Self>) -> Div {
        let strings = self.security_strings();
        let metrics = self.metrics();
        let mut actions = div()
            .flex()
            .flex_none()
            .w(metrics.scale(ACTIONS_WIDTH))
            .justify_end()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        let busy = self.security.busy() || self.security.dialog.is_some();
        let (kind, edit) = match entry.record {
            SecurityRecord::Key(id) => {
                actions = actions.child(self.row_icon_button(
                    format!("security.key.copy.{number}").into(),
                    Icon::Copy,
                    strings.copy_public_key,
                    false,
                    cx,
                    move |view, cx| {
                        cx.stop_propagation();
                        if !view.vault_locked()
                            && let Some(key) = view
                                .security
                                .content
                                .as_ref()
                                .and_then(|vault| vault.key(id))
                        {
                            view.copy_text(key.meta().public_key().to_owned(), cx);
                        }
                    },
                ));
                ("key", SecurityAction::EditKey(id))
            }
            SecurityRecord::Credential(id) => {
                if !entry.subtitle.trim().is_empty() {
                    actions = actions.child(self.row_icon_button(
                        format!("security.credential.copy-user.{number}").into(),
                        Icon::Copy,
                        strings.copy_username,
                        false,
                        cx,
                        move |view, cx| {
                            cx.stop_propagation();
                            if !view.vault_locked()
                                && let Some(user) = view
                                    .security
                                    .content
                                    .as_ref()
                                    .and_then(|vault| vault.credential(id))
                                    .and_then(|entry| entry.meta().user())
                            {
                                view.copy_text(user.to_owned(), cx);
                            }
                        },
                    ));
                }
                actions = actions.child(self.row_icon_button(
                    format!("security.credential.copy-password.{number}").into(),
                    Icon::Lock,
                    strings.copy_password,
                    false,
                    cx,
                    move |view, cx| {
                        cx.stop_propagation();
                        view.security_copy_password(id, cx);
                    },
                ));
                ("credential", SecurityAction::EditCredential(id))
            }
        };
        actions.child(
            self.row_icon_button(
                format!("security.{kind}.edit.{number}").into(),
                Icon::Pencil,
                strings.edit,
                false,
                cx,
                move |view, cx| {
                    cx.stop_propagation();
                    if !view.vault_locked() && !view.security.busy() {
                        view.security_start(edit, cx);
                    }
                },
            )
            .when(busy, |el| el.opacity(0.45)),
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
