//! The same identity, status and actions for every saved protocol.
use super::*;

/// The two lines of a row: the name with what is said beside it, and the address, each
/// ending in an ellipsis where the row is too narrow.
fn row_text(
    title: SharedString,
    subtitle: SharedString,
    monospace: bool,
    beside_title: Option<AnyElement>,
    query: &str,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(metrics.scale(ROW_TEXT_MIN_WIDTH))
        .gap(metrics.space(spacing::HALF))
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.body_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(home_highlighted_line(title, query)),
                )
                .children(beside_title),
        )
        .child(
            div().flex().min_w_0().child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(monospace, |line| {
                        line.font_family(crate::app::terminal::monospace_family())
                    })
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(home_highlighted_line(subtitle, query)),
            ),
        )
}

/// The quiet facts at a row's right end: the group tag, when it was last reached and
/// the state dot.
///
/// They stand in columns of their own: the tag column is left-aligned and the time
/// column right-aligned, both of a fixed width, and a row without a tag or a time leaves
/// its column empty rather than letting the rest slide left (ADR-3). In a window too
/// narrow for them both columns are left out of every row alike.
///
/// The dot is drawn only while this window holds a running session to the record: a
/// record that was only saved has no state to show, and an "offline" it never had would
/// be a guess (R2). Its place is kept either way, so the columns line up.
#[allow(clippy::too_many_arguments)]
fn row_meta(
    number: usize,
    prefix: &'static str,
    show_meta: MetaColumns,
    group: Option<SharedString>,
    last: Option<(SharedString, SharedString)>,
    open: bool,
    query: &str,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Div {
    let dot = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.small_icon_size());
    let tag_column = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_start()
        .w(metrics.scale(ROW_TAG_WIDTH))
        .min_w_0()
        .children(group.map(|group| {
            let marks = if query.is_empty() {
                Vec::new()
            } else {
                crate::app::palette::highlights(group.as_ref(), query)
            };
            #[cfg(test)]
            if !marks.is_empty() {
                home_highlights::record_tag(group.as_ref(), &marks);
            }
            div()
                .id(SharedString::from(format!("{prefix}.tag.{number}")))
                .debug_selector(move || format!("{prefix}.tag.{number}"))
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(group.clone()))
                .child(components::highlighted_text(group, marks))
        }));
    let time_column = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .w(metrics.scale(ROW_TIME_WIDTH))
        .min_w_0()
        .children(last.map(|(last, exact)| {
            div()
                .id(SharedString::from(format!("{prefix}.last.{number}")))
                .debug_selector(move || format!("{prefix}.last.{number}"))
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .tooltip(components::tooltip(exact))
                .child(components::line_text(last))
        }));
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .when(show_meta.tag, |meta| meta.child(tag_column))
        .when(show_meta.time, |meta| meta.child(time_column))
        .child(if open {
            dot.id(SharedString::from(format!("{prefix}.state.{number}")))
                .debug_selector(move || format!("{prefix}.state.{number}"))
                .tooltip(components::tooltip(ux.hosts_status_connected))
                .child(components::status_dot(Tone::Positive, metrics))
                .into_any_element()
        } else {
            dot.into_any_element()
        })
}

/// Reserve one action column for every row, including resting rows. The
/// Enter hint occupies the name column so it cannot move group and time.
fn row_facts_and_actions(meta: Div, connect: Stateful<Div>, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .child(meta)
        .child(
            div()
                .flex()
                .justify_end()
                .w(metrics.scale(ROW_ACTION_WIDTH))
                .child(connect),
        )
}

#[allow(clippy::too_many_arguments)]
fn record_action(
    id: HostId,
    selector: String,
    open: bool,
    emphasized: bool,
    card: bool,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
    strings: &'static Strings,
) -> Stateful<Div> {
    let labels = copy::redesign_ux::redesign_ux_for(copy::Locale::current());
    let (label, tip) = if open {
        (labels.host_switch, labels.host_switch)
    } else {
        (strings.remote_connect, copy::ux().hosts_connect_hint)
    };
    let view = weak.clone();
    components::row_action_button(label, open || emphasized, metrics)
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .when(card, |btn| {
            btn.h(metrics.hit_target())
                .px(metrics.space(spacing::TIGHT))
        })
        .tooltip(components::tooltip(tip))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = view.update(cx, |view, cx| view.open_home_record(id, window, cx));
        })
}

/// The entry to every command a saved record offers (Edit, Duplicate, Delete, etc.).
fn record_more_button(
    selector: String,
    id: HostId,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let open = weak.clone();
    components::icon_only_button(Icon::More, metrics)
        .size(metrics.hit_target())
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .tooltip(components::tooltip(copy::ux().home_card_more))
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = open.update(cx, |view, cx| {
                    view.open_host_menu_at(id, event.position, window, cx);
                });
            },
        )
}

/// One host inside the list: who it is, what it dials, its group, when it was reached,
/// its state, and what can be done with it.
#[allow(clippy::too_many_arguments)]
pub(super) fn saved_record(
    host: &SnapshotRow,
    weak: &WeakEntity<ShelluneView>,
    row_height: Pixels,
    prefix: &'static str,
    query: &str,
    card: bool,
    metrics: Metrics,
    strings: &'static Strings,
    ux: &'static UxStrings,
) -> Stateful<Div> {
    let number = host.number;
    let id = host.id;
    let (row_selector, prefix) = if host.protocol == ProtocolKind::Ssh {
        (prefix, "hosts")
    } else {
        ("hosts.connection", "hosts.connection")
    };
    let selected = host.selected;
    let cursor = host.cursor;
    let pick = weak.clone();
    let open_row = weak.clone();
    let menu_row = weak.clone();
    let state = if cursor || host.enter {
        ControlState::Selected
    } else {
        ControlState::Resting
    };
    // The checkbox shares the avatar's place without erasing the host's identity when
    // simply hovering the card: the avatar stays visible on card hover, and the checkbox
    // appears when pointing directly at the avatar tile or once a selection has started.
    let picking = selected || host.selecting;
    let avatar = super::super::host_avatar(
        host.name.as_ref(),
        host.monogram.as_ref(),
        host.platform.as_ref().map(SharedString::as_ref),
        selected,
        metrics,
    );
    let leading = div()
        .debug_selector(move || format!("{prefix}.leading.{number}"))
        .group(AVATAR_SELECT_GROUP)
        .relative()
        .flex_none()
        .child(if picking {
            avatar.opacity(0.0)
        } else {
            avatar.group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(0.0))
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    components::checkbox_target(selected, metrics)
                        .when(!picking, |boxed| {
                            boxed
                                .opacity(0.0)
                                .group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(1.0))
                        })
                        .id(SharedString::from(format!("{prefix}.select.{number}")))
                        .debug_selector(move || format!("{prefix}.select.{number}"))
                        .tooltip(components::tooltip(ux.hosts_select_start))
                        .on_click(move |_event, _window, cx| {
                            cx.stop_propagation();
                            let _ = pick.update(cx, |view, cx| view.toggle_host_selection(id, cx));
                        }),
                ),
        );
    // Beside the name a card carries only what belongs to the name: a live session's
    // pill. The protocol tag was always "SSH" on a card, and the warnings pushed the
    // name out of its own row, so a card said what was missing and never who it was.
    // On a card the warnings sit at its foot as compact badges instead.
    let beside = if card {
        host.open
            .then(|| card_live_pill(number, prefix, metrics, ux).into_any_element())
    } else {
        Some(
            div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(protocol_mark(host, prefix, query, metrics))
                .children(authentication_warnings(host, prefix, false, metrics))
                .into_any_element(),
        )
    };
    let last = host
        .last
        .clone()
        .map(|last| (last, host.last_exact.clone().unwrap_or_default()));

    let connect_button = record_action(
        id,
        format!("{prefix}.connect.{number}"),
        host.open,
        cursor || host.enter,
        card,
        weak,
        metrics,
        strings,
    );

    let frame = if card {
        card_frame(state, selected, host.open, metrics)
    } else {
        components::list_row_frame(state, metrics)
            // A picked row is a soft tint: picked rows sit next to each other, and an
            // outline on each of them would stack into a grid of borders.
            .when(selected, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
    };
    let frame = frame
        .h(row_height)
        .id(SharedString::from(format!("host-record-{id}")))
        .debug_selector(move || format!("{row_selector}.{number}"))
        // A pressed card sinks a step, so a press is felt before the double press
        // that connects it lands.
        .when(card, |card| {
            card.active(|style| {
                style.bg(theme::swatch_over(palette::SURFACE_PRESSED, palette::CARD))
            })
        })
        // A single press points at the row; a double press opens it; a right press
        // offers every action on the record.
        .on_click(move |event, window, cx| {
            if event.click_count() >= 2 {
                let _ = open_row.update(cx, |view, cx| view.open_home_record(id, window, cx));
            } else {
                let _ = open_row.update(cx, |view, cx| view.point_at_host(id, cx));
            }
        })
        .on_mouse_down(
            gpui::MouseButton::Right,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = menu_row.update(cx, |view, cx| view.open_host_menu(id, event, window, cx));
            },
        );
    let text = row_text(
        host.name.clone(),
        host.target.clone(),
        true,
        beside,
        query,
        metrics,
    );
    let hint = host
        .enter
        .then(|| enter_keycap(format!("{prefix}.enter.{number}"), metrics, ux));
    let star = favorite_star(
        host.favorite,
        cursor,
        format!("{prefix}.favorite.{number}"),
        id,
        weak,
        metrics,
    );
    let more = record_more_button(format!("{prefix}.more.{number}"), id, weak, metrics);
    if card {
        return frame
            .child(card_head(
                leading,
                text,
                format!("{prefix}.card.text.{number}"),
                card_tooltip_if_needed(&host.name, &host.target),
                star,
                more,
                metrics,
            ))
            .child(card_foot(
                card_facts(host, prefix, last, query, metrics),
                hint,
                connect_button,
                metrics,
            ));
    }
    frame
        .child(leading)
        .child(
            text.id(SharedString::from(format!("{prefix}.identity.{number}")))
                .debug_selector(move || format!("{prefix}.identity.{number}"))
                .tooltip(components::tooltip(format!(
                    "{}\n{}",
                    host.name, host.target
                ))),
        )
        .children(hint)
        .child(row_facts_and_actions(
            row_meta(
                number,
                prefix,
                host.show_meta,
                host.group.clone(),
                last,
                host.open,
                query,
                metrics,
                ux,
            ),
            connect_button,
            metrics,
        ))
        .child(star)
        .child(more)
}

/// The frame of one record's card: a white sheet in the light, the panel layer in the
/// dark, with the keyboard's card outlined in the accent, a live session gently rimmed
/// in the positive tone, and a picked card tinted.
fn card_frame(state: ControlState, picked: bool, open: bool, metrics: Metrics) -> Div {
    let chosen = state != ControlState::Resting;
    let fill = if picked {
        theme::swatch(palette::ACCENT_TINT)
    } else if chosen {
        theme::swatch_over(palette::SURFACE_SELECTED, palette::CARD)
    } else {
        theme::swatch(palette::CARD)
    };
    let edge = if chosen {
        theme::swatch(palette::ACCENT)
    } else if open && !picked {
        theme::faded(theme::swatch(palette::POSITIVE), 0.38)
    } else {
        theme::swatch(palette::BORDER)
    };
    div()
        .group(components::ROW_GROUP)
        .relative()
        .flex()
        .flex_col()
        .justify_between()
        .flex_1()
        .min_w_0()
        .px(metrics.space(spacing::SNUG))
        .py(metrics.space(spacing::SNUG))
        .rounded(metrics.radius_large())
        .bg(fill)
        .border_1()
        .border_color(edge)
        .cursor_pointer()
        .when(!picked && !chosen, |card| {
            card.hover(|style| {
                style
                    .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::CARD))
                    // The pointer's card takes the accent at its edge: a grid of grey
                    // frames gives the eye nothing to land on, and the one card a
                    // press or a double press will act on should say so itself.
                    .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.55))
                    // The card under the pointer lifts a little off the page.
                    .elevation(theme::Elevation::Raised)
            })
        })
}

/// Routes and domains always get a full tooltip, even on a narrow card.
fn card_tooltip_if_needed(name: &str, target: &str) -> Option<String> {
    (name.chars().count() > CARD_TOOLTIP_NAME_CHARS
        || target.contains(['→', '\\'])
        || target.chars().count() > CARD_TOOLTIP_TARGET_CHARS)
        .then(|| format!("{name}\n{target}"))
}

/// The head of a card: the tile, the name and address, the favourite star and the menu.
/// Hovering keeps every element in place so resting and hovered states read as one object.
fn card_head(
    leading: impl IntoElement,
    text: Div,
    id: String,
    whole: Option<String>,
    star: Stateful<Div>,
    more: Stateful<Div>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::TIGHT + 2.0))
        .w_full()
        .min_w_0()
        .child(leading)
        .child(
            div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .flex()
                .flex_1()
                .min_w_0()
                .when_some(whole, |el, whole| {
                    el.tooltip(components::tooltip(SharedString::from(whole)))
                })
                .child(text.w_full()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HALF))
                .child(star)
                .child(more),
        )
}

/// The foot of a card: its facts on the left and its Connect/Switch action on the right
/// in a non-overlapping layout separated from the head by a quiet hairline. Edit/Duplicate/Delete
/// stay in the More menu and keyboard shortcuts so resting cards remain calm (R3).
fn card_foot(
    facts: Div,
    hint: Option<Stateful<Div>>,
    connect: Stateful<Div>,
    metrics: Metrics,
) -> Div {
    let actions = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .gap(metrics.space(spacing::HAIRLINE))
        .children(hint)
        .child(connect);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .child(facts)
        .child(actions)
}

/// The live-session pill shown beside a connected record's title on a card.
fn card_live_pill(
    number: usize,
    prefix: &'static str,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Stateful<Div> {
    let connected_label =
        copy::session_state_label(&SessionState::Connected, copy::Locale::current());
    div()
        .id(SharedString::from(format!("{prefix}.state.{number}")))
        .debug_selector(move || format!("{prefix}.state.{number}"))
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF))
        .h(metrics.scale(TAG_HEIGHT))
        .px(metrics.space(spacing::NARROW))
        .rounded_full()
        .bg(theme::swatch(palette::POSITIVE_TINT))
        .border_1()
        .border_color(theme::faded(theme::swatch(palette::POSITIVE), 0.28))
        .text_size(metrics.caption_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::POSITIVE))
        .tooltip(components::tooltip(ux.hosts_status_connected))
        .child(components::status_dot(Tone::Positive, metrics))
        .child(components::line_text(connected_label))
}

/// Saved passwords and key files that have gone away need attention. Records
/// intentionally set to prompt at connection time use the plain key glyph.
fn protocol_mark(record: &SnapshotRow, prefix: &'static str, query: &str, metrics: Metrics) -> Div {
    let protocol = record.protocol.label();
    let number = record.number;
    let mut mark = div()
        .debug_selector(move || format!("{prefix}.protocol.{number}"))
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF))
        .text_size(metrics.caption_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(home_highlighted_line(SharedString::from(protocol), query));
    if record.ask_on_connect {
        let labels = copy::redesign_ux::redesign_ux_for(copy::Locale::current());
        let words = copy::import_for(copy::Locale::current());
        let key_tip = format!(
            "{}\n{}",
            labels.host_ask_when_connecting, words.host_credential_missing_tip
        );
        mark = mark.child(
            div()
                .id(SharedString::from(format!(
                    "{prefix}.credential-missing.{number}"
                )))
                .debug_selector(move || format!("{prefix}.credential-missing.{number}"))
                .flex()
                .items_center()
                .justify_center()
                .h(metrics.scale(TAG_HEIGHT))
                .tooltip(components::tooltip(key_tip))
                .child(icons::icon(
                    Icon::Key,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )),
        );
    }
    mark
}

fn authentication_warnings(
    record: &SnapshotRow,
    prefix: &'static str,
    card: bool,
    metrics: Metrics,
) -> Option<Div> {
    if record.key_missing.is_none() && record.vault_missing.is_none() {
        return None;
    }
    let mut badges = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF));
    for (kind, icon, issue) in [
        ("key-missing", Icon::Key, &record.key_missing),
        ("vault-missing", Icon::Lock, &record.vault_missing),
    ] {
        let Some((label, tip)) = issue else {
            continue;
        };
        let id = format!("{prefix}.{kind}.{}", record.number);
        let badge = if card {
            card_warning_badge(icon, tip.clone(), id, metrics)
        } else {
            div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .min_w_0()
                .flex_shrink()
                .tooltip(components::tooltip(tip.clone()))
                .child(components::chip_within(
                    label.clone(),
                    Tone::Warning,
                    metrics,
                ))
        };
        badges = badges.child(badge);
    }
    Some(badges)
}

fn card_warning_badge(
    icon: Icon,
    tip: SharedString,
    selector: String,
    metrics: Metrics,
) -> Stateful<Div> {
    let ink = theme::swatch(palette::WARNING);
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(CARD_WARNING_SIZE))
        .rounded_full()
        .bg(theme::swatch(palette::WARNING_TINT))
        .border_1()
        .border_color(theme::faded(ink, 0.28))
        .tooltip(components::tooltip(tip))
        .child(icons::icon(icon, metrics.scale(CARD_WARNING_ICON), ink))
}

/// Keep the protocol and any broken references in view. Long group names
/// and tags may truncate, with their complete values available on hover.
fn card_facts(
    record: &SnapshotRow,
    prefix: &'static str,
    last: Option<(SharedString, SharedString)>,
    query: &str,
    metrics: Metrics,
) -> Div {
    let number = record.number;
    let group = record.group.clone();
    let tags = &record.tags;
    let mut facts = div()
        .flex()
        .flex_1()
        .items_center()
        .gap(metrics.space(spacing::NARROW))
        .min_w_0()
        .overflow_hidden()
        .child(protocol_mark(record, prefix, query, metrics))
        .children(authentication_warnings(record, prefix, true, metrics))
        .children(group.map(|group| {
            let marks = if query.is_empty() {
                Vec::new()
            } else {
                crate::app::palette::highlights(group.as_ref(), query)
            };
            let pill = if marks.is_empty() {
                components::tag(group.clone(), metrics)
            } else {
                highlighted_tag(group.clone(), marks, metrics)
            };
            pill.flex_shrink()
                .min_w(metrics.scale(CARD_TAG_MIN_WIDTH))
                .max_w(metrics.scale(CARD_TAG_MAX_WIDTH))
                .id(SharedString::from(format!("{prefix}.tag.{number}")))
                .tooltip(components::tooltip(group))
                .debug_selector(move || format!("{prefix}.tag.{number}"))
        }));
    const HOST_TAG_MAX_WIDTH: f32 = 84.0;
    for (tag_idx, tag) in tags.iter().take(2).enumerate() {
        facts = facts.child(
            components::tag(SharedString::from(format!("#{tag}")), metrics)
                .flex_shrink()
                .max_w(metrics.scale(HOST_TAG_MAX_WIDTH))
                .id(SharedString::from(format!(
                    "{prefix}.host_tag.{number}.{tag_idx}"
                )))
                .tooltip(components::tooltip(tag.clone()))
                .debug_selector(move || format!("{prefix}.host_tag.{number}.{tag_idx}")),
        );
    }
    if tags.len() > 2 {
        let extra = tags.len() - 2;
        facts = facts.child(
            components::tag(SharedString::from(format!("+{extra}")), metrics)
                .flex_none()
                .id(SharedString::from(format!(
                    "{prefix}.host_tag.{number}.more"
                )))
                .tooltip(components::tooltip(
                    tags.iter()
                        .skip(2)
                        .map(|tag| format!("#{tag}"))
                        .collect::<Vec<_>>()
                        .join(" · "),
                )),
        );
    }
    facts.children(last.map(|(last, exact)| {
        div()
            .id(SharedString::from(format!("{prefix}.last.{number}")))
            .debug_selector(move || format!("{prefix}.last.{number}"))
            .flex_shrink()
            .min_w_0()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .tooltip(components::tooltip(exact))
            .child(
                icons::icon(
                    Icon::Clock,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_PLACEHOLDER),
                )
                .flex_none(),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(components::line_text(last)),
            )
    }))
    // The warnings come last, so a card reads group, time, then what it lacks.
}

/// The keycap a row shows while Enter in the search opens it, named by its tooltip.
fn enter_keycap(selector: String, metrics: Metrics, ux: &'static UxStrings) -> Stateful<Div> {
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex_none()
        .tooltip(components::tooltip(ux.home_enter_first_hint))
        .child(components::kbd(ux.home_quick_enter, metrics))
}

/// The favourite mark of a row: a filled star that stays in view on a favourite, an
/// outline that appears with the pointer or the keyboard cursor on any other (R1).
///
/// The press stops at the star, so marking a host never also points at or opens it.
fn favorite_star(
    favorite: bool,
    cursor: bool,
    selector: String,
    id: HostId,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let ux = copy::ux();
    let hover = theme::swatch(palette::SURFACE_HOVER);
    let toggled = weak.clone();
    let element_id = SharedString::from(selector.clone());
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.hit_target())
        .rounded(metrics.radius_small())
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .when(!favorite && !cursor, |star| {
            star.opacity(0.0)
                .group_hover(components::ROW_GROUP, |style| style.opacity(1.0))
        })
        .child(icons::icon(
            if favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            },
            metrics.small_icon_size(),
            theme::swatch(if favorite {
                palette::ACCENT
            } else {
                palette::TEXT_SECONDARY
            }),
        ))
        .id(element_id)
        .debug_selector(move || selector.clone())
        .tooltip(components::tooltip(if favorite {
            ux.favorite_remove
        } else {
            ux.favorite_add
        }))
        .on_click(move |_event, _window, cx| {
            cx.stop_propagation();
            let _ = toggled.update(cx, |view, cx| view.toggle_favorite(id, cx));
        })
}
