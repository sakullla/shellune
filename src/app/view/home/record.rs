//! The same identity, status and actions for every saved protocol.
use super::*;

/// The line height of a record's name and address, relative to their text.
const ROW_LINE_HEIGHT: f32 = 1.3;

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
        // The two lines of one record sit closer to each other than to the next record's.
        .line_height(gpui::relative(ROW_LINE_HEIGHT))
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

/// A row's commands, in the order Tab walks them.
#[derive(Clone, Copy)]
enum RowAction {
    Favorite,
    Edit,
    More,
}

/// One command of a row, as a square button.
///
/// Only the row under the keyboard cursor gives its buttons a place in the focus order
/// (see [`ShelluneView::host_action_key`]), so a list of any length has three stops.
/// A press with the pointer leaves the keys with the list.
fn row_command(
    host: &SnapshotRow,
    action: RowAction,
    prefix: &'static str,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let ux = copy::ux();
    let id = host.id;
    let (name, tip) = match action {
        RowAction::Favorite if host.favorite => ("favorite", ux.favorite_remove),
        RowAction::Favorite => ("favorite", ux.favorite_add),
        RowAction::Edit => ("edit", copy::Locale::current().strings().host_edit),
        RowAction::More => ("more", ux.home_card_more),
    };
    let selector = format!("{prefix}.{name}.{}", host.number);
    let button = match action {
        RowAction::Favorite => favorite_star(host.favorite, metrics),
        RowAction::Edit => components::icon_only_button(Icon::Pencil, metrics),
        RowAction::More => components::icon_only_button(Icon::More, metrics),
    }
    .size(metrics.hit_target())
    .id(SharedString::from(selector.clone()))
    .debug_selector(move || selector.clone())
    .tooltip(components::tooltip(tip));
    let button = match &host.action_focus {
        Some(stops) => components::tab_button(button).track_focus(&stops[action as usize]),
        None => button,
    };
    let pressed = weak.clone();
    let run = weak.clone();
    button
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            window.prevent_default();
            let _ = pressed.update(cx, |view, cx| {
                window.focus(&view.destination_focus(view.workspace.destination()).clone());
                // The menu opens on the press, under the pointer, as every menu does.
                if matches!(action, RowAction::More) {
                    cx.stop_propagation();
                    view.open_host_menu_at(id, event.position, window, cx);
                }
            });
        })
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            let _ = run.update(cx, |view, cx| match action {
                RowAction::Favorite => view.toggle_favorite(id, cx),
                RowAction::Edit => view.edit_saved_connection(id, cx),
                RowAction::More if event.is_keyboard() => {
                    view.open_host_menu_at(id, event.position(), window, cx);
                }
                RowAction::More => {}
            });
        })
}

/// A row's commands under the one rule for hiding them. A favourite's star is a state as
/// well as a command, so it stays in view, in the place the hidden star would take.
///
/// A press in the gap between two of them is spent here rather than opening the host.
fn row_actions(
    host: &SnapshotRow,
    prefix: &'static str,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let number = host.number;
    let gap = metrics.space(spacing::HALF);
    let command = |action| row_command(host, action, prefix, weak, metrics);
    let quiet = div()
        .flex()
        .items_center()
        .gap(gap)
        .when(!host.favorite, |quiet| {
            quiet.child(command(RowAction::Favorite))
        })
        .child(command(RowAction::Edit))
        .child(command(RowAction::More));
    div()
        .id(SharedString::from(format!("{prefix}.commands.{number}")))
        .flex()
        .flex_none()
        .items_center()
        .gap(gap)
        .on_click(|_, _, cx| cx.stop_propagation())
        .when(host.favorite, |row| row.child(command(RowAction::Favorite)))
        .child(components::RevealedActions::new(
            format!("{prefix}.actions.{number}"),
            components::ROW_GROUP,
            components::Attention {
                selected: host.selected,
                cursor: host.cursor || host.enter,
                menu_open: host.menu_open,
            },
            quiet,
        ))
}

/// What pointing at a row says: who it is in full, whether it will ask for a password,
/// and what a press does.
fn row_tooltip(host: &SnapshotRow) -> String {
    let labels = copy::redesign_ux::redesign_ux_for(copy::Locale::current());
    let mut lines = vec![host.name.to_string(), host.target.to_string()];
    if host.ask_on_connect {
        lines.push(labels.host_ask_when_connecting.to_owned());
    }
    lines.push(
        if host.selecting {
            labels.host_press_selects
        } else if host.open {
            labels.host_press_switches
        } else {
            copy::ux().hosts_connect_hint
        }
        .to_owned(),
    );
    lines.join("\n")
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
            // The whole tile selects, not only the box drawn in it: a press on its edge
            // would otherwise connect.
            div()
                .id(SharedString::from(format!("{prefix}.select.{number}")))
                .debug_selector(move || format!("{prefix}.select.{number}"))
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(components::tooltip(ux.hosts_select_start))
                .on_click(move |_event, _window, cx| {
                    cx.stop_propagation();
                    let _ = pick.update(cx, |view, cx| view.toggle_host_selection(id, cx));
                })
                .child(
                    components::checkbox_target(selected, metrics).when(!picking, |boxed| {
                        boxed
                            .opacity(0.0)
                            .group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(1.0))
                    }),
                ),
        );
    // Beside the name stands only what changes what a press does: a live session on a
    // card, the protocol when it is not SSH, and a reference that is broken.
    let beside = if card {
        host.open
            .then(|| card_live_pill(number, prefix, metrics, ux).into_any_element())
    } else {
        let marks = [
            protocol_mark(host, prefix, query, metrics),
            authentication_warnings(host, prefix, false, metrics),
        ];
        marks.iter().any(Option::is_some).then(|| {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(metrics.space(spacing::NARROW))
                .children(marks.into_iter().flatten())
                .into_any_element()
        })
    };
    let last = host
        .last
        .clone()
        .map(|last| (last, host.last_exact.clone().unwrap_or_default()));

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
        // A pressed card sinks a step, so the press is felt before the page changes.
        .when(card, |card| {
            card.active(|style| {
                style.bg(theme::swatch_over(palette::SURFACE_PRESSED, palette::CARD))
            })
        })
        // A press opens the record or, while picking, picks it; a right press offers
        // every action on it.
        .on_click(move |event, window, cx| {
            if let gpui::ClickEvent::Mouse(click) = event {
                let _ = open_row.update(cx, |view, cx| {
                    view.press_home_record(id, click, window, cx);
                });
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
    let actions = row_actions(host, prefix, weak, metrics);
    if card {
        return frame
            .child(card_head(
                leading,
                text,
                format!("{prefix}.card.text.{number}"),
                card_tooltip(host),
                actions,
                metrics,
            ))
            .child(card_foot(
                card_facts(host, prefix, last, query, metrics),
                hint,
                metrics,
            ));
    }
    frame
        .child(leading)
        .child(
            text.id(SharedString::from(format!("{prefix}.identity.{number}")))
                .debug_selector(move || format!("{prefix}.identity.{number}"))
                .tooltip(components::tooltip(row_tooltip(host))),
        )
        .children(hint)
        .child(row_meta(
            number,
            prefix,
            host.show_meta,
            host.group.clone(),
            last,
            host.open,
            query,
            metrics,
            ux,
        ))
        .child(actions)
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
                    // press will act on should say so itself.
                    .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.55))
                    // The card under the pointer lifts a little off the page.
                    .elevation(theme::Elevation::Raised)
            })
        })
}

/// A card that shows all it has stays unobscured. Routes and domains always get a full
/// tooltip, even on a narrow card.
fn card_tooltip(host: &SnapshotRow) -> Option<String> {
    let target = host.target.as_ref();
    (host.ask_on_connect
        || host.name.chars().count() > CARD_TOOLTIP_NAME_CHARS
        || target.contains(['→', '\\'])
        || target.chars().count() > CARD_TOOLTIP_TARGET_CHARS)
        .then(|| row_tooltip(host))
}

/// The head of a card: the tile, the name and address, and the card's commands.
/// Hovering keeps every element in place so resting and hovered states read as one object.
fn card_head(
    leading: impl IntoElement,
    text: Div,
    id: String,
    whole: Option<String>,
    actions: Stateful<Div>,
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
        .child(actions)
}

/// The foot of a card: its quiet facts, and the Enter keycap of a search's first match.
fn card_foot(facts: Div, hint: Option<Stateful<Div>>, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .child(facts)
        .children(hint)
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

/// The protocol of a record that is not SSH. SSH is what a saved host is unless it says
/// otherwise, so naming it on every row told nobody anything (R4).
fn protocol_mark(
    record: &SnapshotRow,
    prefix: &'static str,
    query: &str,
    metrics: Metrics,
) -> Option<Div> {
    let number = record.number;
    (record.protocol != ProtocolKind::Ssh).then(|| {
        div()
            .debug_selector(move || format!("{prefix}.protocol.{number}"))
            .flex_none()
            .text_size(metrics.caption_size())
            .font_weight(metrics.medium_weight())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(home_highlighted_line(
                SharedString::from(record.protocol.label()),
                query,
            ))
    })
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
        .children(protocol_mark(record, prefix, query, metrics))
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

/// The favourite mark: a filled star on a favourite, an outline on any other (R1).
fn favorite_star(favorite: bool, metrics: Metrics) -> Div {
    let hover = theme::swatch(palette::SURFACE_HOVER);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(metrics.radius_small())
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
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
}
