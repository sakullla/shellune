//! The same identity, status and actions for every saved protocol.
use super::*;

/// The line height of a record's name and address, relative to their text.
const ROW_LINE_HEIGHT: f32 = 1.3;

/// The most of a row's second line that the group or tag a search found may take.
const FOUND_BY_SHARE: f32 = 0.6;

/// The two lines of a row: the name and the address with what is said beside each, both
/// ending in an ellipsis where the row is too narrow.
fn row_text(
    title: SharedString,
    subtitle: SharedString,
    beside_title: Option<AnyElement>,
    beside_subtitle: Option<Stateful<Div>>,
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
        .gap(metrics.roomy(spacing::HALF, spacing::HAIRLINE))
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
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(home_highlighted_line(subtitle, query)),
                )
                .children(beside_subtitle),
        )
}

/// Why a search found the record, when neither its name nor its address says so: the group
/// or tag that holds the phrase. It keeps its place in a narrow row, where the address
/// gives way first.
fn found_by_mark(
    host: &SnapshotRow,
    prefix: &'static str,
    query: &str,
    metrics: Metrics,
) -> Option<Stateful<Div>> {
    let reason = host.found_by.clone()?;
    let number = host.number;
    let marks = crate::app::palette::highlights(reason.as_ref(), query);
    #[cfg(test)]
    home_highlights::record_tag(reason.as_ref(), &marks);
    Some(
        div()
            .id(SharedString::from(format!("{prefix}.found.{number}")))
            .debug_selector(move || format!("{prefix}.found.{number}"))
            .flex_none()
            .max_w(gpui::relative(FOUND_BY_SHARE))
            .truncate()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .tooltip(components::tooltip(reason.clone()))
            .child(components::highlighted_text(reason, marks)),
    )
}

/// The quiet facts at a row's right end: when it was last reached and the state dot.
///
/// The time stands in a column of a fixed width, and a row without one leaves it empty
/// rather than letting the rest slide (ADR-3). In a window too narrow for it the column
/// is left out of every row alike.
///
/// The dot is drawn only while this window holds a running session to the record: a
/// record that was only saved has no state to show, and an "offline" it never had would
/// be a guess (R2). Its place is kept either way, so the columns line up.
#[allow(clippy::too_many_arguments)]
fn row_meta(
    number: usize,
    prefix: &'static str,
    show_time: bool,
    last: Option<(SharedString, SharedString)>,
    open: bool,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Div {
    let dot = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.small_icon_size());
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
        .when(show_time, |meta| meta.child(time_column))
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
/// While records are being picked the row offers its checkbox alone, and only the
/// keyboard's row keeps its commands; the others keep their place empty.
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
    let hidden = if host.favorite { 2 } else { 3 };
    if host.selecting && !host.cursor && !host.menu_open {
        #[allow(clippy::cast_precision_loss)]
        let room = metrics.hit_target() * hidden as f32 + gap * (hidden - 1) as f32;
        return div()
            .id(SharedString::from(format!("{prefix}.commands.{number}")))
            .flex()
            .flex_none()
            .items_center()
            .gap(gap)
            .when(host.favorite, |row| {
                row.child(
                    favorite_star(true, metrics)
                        .size(metrics.hit_target())
                        .debug_selector(move || format!("{prefix}.favorite.{number}")),
                )
            })
            .child(div().flex_none().w(room));
    }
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
                selected: false,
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

/// One host inside the list: who it is, what it dials, when it was reached, its state, and
/// what can be done with it.
pub(super) fn saved_record(
    host: &SnapshotRow,
    weak: &WeakEntity<ShelluneView>,
    row_height: Pixels,
    prefix: &'static str,
    query: &str,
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
    // simply hovering the row: the avatar stays visible on row hover, and the checkbox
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
    // Beside the name stands only what changes what a press does: the protocol when it is
    // not SSH, and a reference that is broken.
    let marks = [
        protocol_mark(host, prefix, query, metrics),
        authentication_warnings(host, prefix, metrics),
    ];
    let beside = marks.iter().any(Option::is_some).then(|| {
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .children(marks.into_iter().flatten())
            .into_any_element()
    });
    let last = host
        .last
        .clone()
        .map(|last| (last, host.last_exact.clone().unwrap_or_default()));

    let frame = components::list_row_frame(state, metrics)
        // A picked row is a soft tint: picked rows sit next to each other, and an outline
        // on each of them would stack into a grid of borders.
        .when(selected, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
        .h(row_height)
        .id(SharedString::from(format!("host-record-{id}")))
        .debug_selector(move || format!("{row_selector}.{number}"))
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
        beside,
        found_by_mark(host, prefix, query, metrics),
        query,
        metrics,
    );
    let hint = host
        .enter
        .then(|| enter_keycap(format!("{prefix}.enter.{number}"), metrics, ux));
    let actions = row_actions(host, prefix, weak, metrics);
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
            host.show_time,
            last,
            host.open,
            metrics,
            ux,
        ))
        .child(actions)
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
    for (kind, issue) in [
        ("key-missing", &record.key_missing),
        ("vault-missing", &record.vault_missing),
    ] {
        let Some((label, tip)) = issue else {
            continue;
        };
        let id = format!("{prefix}.{kind}.{}", record.number);
        let badge = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .min_w_0()
            .flex_shrink()
            .tooltip(components::tooltip(tip.clone()))
            .child(components::chip_within(
                label.clone(),
                Tone::Warning,
                metrics,
            ));
        badges = badges.child(badge);
    }
    Some(badges)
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
