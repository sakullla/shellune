//! The same identity, status and actions for every saved protocol.
use super::*;

/// The line height of a record's name and address, relative to their text.
const ROW_LINE_HEIGHT: f32 = 1.3;

/// The most of a row's second line that the group or tag a search found may take.
const FOUND_BY_SHARE: f32 = 0.6;

/// How much sooner than the name a warning's words give up their room. The name is what
/// tells one host from the next, so it is cut only once the warning is down to its mark.
const WARNING_SHRINK: f32 = 1000.0;

/// The height of a row's two lines of text.
fn row_text_height(metrics: Metrics) -> Pixels {
    (metrics.body_size() + metrics.caption_size()) * ROW_LINE_HEIGHT + row_line_gap(metrics)
}

/// The space between the two lines. They sit closer to each other than to the next record's.
fn row_line_gap(metrics: Metrics) -> Pixels {
    metrics.roomy(spacing::HALF, spacing::HAIRLINE)
}

/// The two lines of a row: the name and the address with what is said beside each, both
/// ending in an ellipsis where the row is too narrow.
fn row_text(
    name_selector: String,
    title: SharedString,
    subtitle: SharedString,
    beside_title: Vec<AnyElement>,
    beside_subtitle: Option<Stateful<Div>>,
    query: &str,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(metrics.scale(ROW_TEXT_MIN_WIDTH))
        .line_height(gpui::relative(ROW_LINE_HEIGHT))
        .gap(row_line_gap(metrics))
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .min_w_0()
                .child(
                    div()
                        .debug_selector(move || name_selector)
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

/// The mark beside the name of a record this window holds a running session to. A record
/// that was only saved has no state to show, and an "offline" it never had would be a
/// guess (R2).
fn open_mark(
    host: &SnapshotRow,
    prefix: &'static str,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Option<AnyElement> {
    let number = host.number;
    host.open.then(|| {
        div()
            .id(SharedString::from(format!("{prefix}.state.{number}")))
            .debug_selector(move || format!("{prefix}.state.{number}"))
            .flex_none()
            .tooltip(components::tooltip(ux.hosts_status_connected))
            .child(components::status_dot(Tone::Positive, metrics))
            .into_any_element()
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

/// The end of a row: when the record was last reached with the star of a favourite and,
/// over the same place while the row has the pointer or the keyboard, its commands. The
/// row's tooltip keeps the time.
///
/// The end is as wide as what it says, so a row with nothing to say there leaves the room
/// to its name and address. The row under the keyboard keeps the room its commands need;
/// under the pointer they lie over the end of the text, whose start never moves.
///
/// While records are being picked the row offers its checkbox alone, and only the
/// keyboard's row keeps its commands.
///
/// A press in the gap between two of them is spent here rather than opening the host.
fn row_end(
    host: &SnapshotRow,
    prefix: &'static str,
    weak: &WeakEntity<ShelluneView>,
    grid_mode: bool,
    metrics: Metrics,
) -> Div {
    let number = host.number;
    let gap = metrics.space(spacing::HALF);
    let hit = metrics.hit_target();
    let width = hit * 3.0 + gap * 2.0;
    let attention = components::Attention {
        selected: false,
        cursor: host.cursor || host.enter,
        menu_open: host.menu_open,
    };
    let offered = !host.selecting || host.cursor || host.menu_open;
    let facts = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(metrics.space(spacing::NARROW))
        .when(offered && attention.holds(), |facts| facts.opacity(0.0))
        .when(offered && !attention.holds(), |facts| {
            facts.group_hover(components::ROW_GROUP, |style| style.opacity(0.0))
        })
        .children(host.last.clone().map(|last| {
            div()
                .debug_selector(move || format!("{prefix}.last.{number}"))
                .whitespace_nowrap()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(components::line_text(last))
        }))
        .when(host.favorite, |facts| {
            facts.child(
                div()
                    .debug_selector(move || format!("{prefix}.starred.{number}"))
                    .flex_none()
                    .child(star_icon(true, metrics)),
            )
        });
    let end = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .h(hit)
        .when(offered && attention.holds(), |end| end.min_w(width))
        .child(facts);
    if !offered {
        return end;
    }
    let command = |action| row_command(host, action, prefix, weak, metrics);
    let lead = metrics.space(spacing::TIGHT);
    let height = hit.max(row_text_height(metrics));
    // The row's own fill under the pointer, so the text ends where the commands begin.
    let fill = if host.selected {
        palette::ACCENT_TINT
    } else {
        palette::SURFACE_HOVER
    };
    let surface = if grid_mode {
        palette::CARD
    } else {
        palette::PAGE
    };
    let commands = div()
        .flex()
        .items_center()
        .gap(gap)
        .h(height)
        .when(!attention.holds(), |commands| {
            commands.pl(lead).bg(theme::swatch_over(fill, surface))
        })
        .child(command(RowAction::Favorite))
        .child(command(RowAction::Edit))
        .child(command(RowAction::More));
    end.child(
        div()
            .id(SharedString::from(format!("{prefix}.commands.{number}")))
            .absolute()
            .right_0()
            .top((hit - height) / 2.0)
            .w(width + lead)
            .h(height)
            .flex()
            .justify_end()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(components::RevealedActions::new(
                format!("{prefix}.actions.{number}"),
                components::ROW_GROUP,
                attention,
                commands,
            )),
    )
}

/// What pointing at a row says: who it is in full, when it was reached, which credential is
/// missing, whether it will ask for a password, and what a press does.
pub(super) fn row_tooltip(host: &SnapshotRow) -> String {
    let labels = copy::redesign_ux::redesign_ux_for(copy::Locale::current());
    let mut lines = vec![host.name.to_string(), host.target.to_string()];
    lines.extend(host.notes.as_ref().map(ToString::to_string));
    lines.extend(host.last_exact.as_ref().map(ToString::to_string));
    // Under the pointer the commands may lie over the warning's mark, so the row says it too.
    lines.extend(authentication_problem(host));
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

/// One host inside the list or spacious grid: who it is, what it dials, when it was
/// reached, its state, and what can be done with it (R2).
#[allow(clippy::too_many_arguments)]
pub(super) fn saved_record(
    host: &SnapshotRow,
    weak: &WeakEntity<ShelluneView>,
    row_height: Pixels,
    prefix: &'static str,
    query: &str,
    grid_mode: bool,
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
        host.color,
        selected,
        metrics,
    );
    let avatar = div()
        .when(host.color.is_some(), |slot| {
            slot.debug_selector(move || format!("{prefix}.color.{number}"))
        })
        .child(avatar);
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
    let beside = [
        open_mark(host, prefix, metrics, ux),
        protocol_mark(host, prefix, query, metrics).map(IntoElement::into_any_element),
        authentication_warning(host, prefix, metrics).map(IntoElement::into_any_element),
    ]
    .into_iter()
    .flatten()
    .collect();
    // Borderless minimalist row in default list mode, or soft borderless tile in
    // optional spacious 2–3 column grid mode (R2).
    let base_surface = if grid_mode {
        palette::CARD
    } else {
        palette::PAGE
    };
    let drag_id = host.id;
    let drag_name = host.name.clone();
    let drop_id = host.id;
    let drop_weak = weak.clone();
    let frame = if grid_mode {
        components::spacious_grid_tile(state, metrics)
    } else {
        components::minimal_list_row(state, metrics)
    }
    .when(selected, |row| {
        row.bg(theme::swatch_over(palette::ACCENT_TINT, base_surface))
    })
    .group(components::ROW_GROUP)
    .cursor_pointer()
    .w_full()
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
    )
    .when(host.protocol == ProtocolKind::Ssh, move |row| {
        row.on_drag(
            HostDrag {
                id: drag_id,
                name: drag_name.clone(),
            },
            move |drag, _offset, _window, cx| {
                cx.new(|_| HostDragLabel {
                    name: drag.name.clone(),
                })
            },
        )
        .can_drop(move |value, _window, _app| {
            value
                .downcast_ref::<HostDrag>()
                .is_some_and(|drag| drag.id != drop_id)
        })
        .drag_over::<HostDrag>(move |style, drag, _window, _cx| {
            if drag.id != drop_id {
                style.bg(theme::swatch(palette::ACCENT_TINT))
            } else {
                style
            }
        })
        .on_drop(move |drag: &HostDrag, _window, cx| {
            let _ = drop_weak.update(cx, |view, cx| {
                view.reorder_host_before(drag.id, drop_id, cx);
            });
        })
    });
    let text = row_text(
        format!("{prefix}.name.{number}"),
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
    let end = row_end(host, prefix, weak, grid_mode, metrics);
    frame
        .child(leading)
        .child(
            text.id(SharedString::from(format!("{prefix}.identity.{number}")))
                .debug_selector(move || format!("{prefix}.identity.{number}"))
                .tooltip(components::tooltip(row_tooltip(host))),
        )
        .children(hint)
        .child(end)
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

/// Which credential of the record is missing and what to do about it.
fn authentication_problem(record: &SnapshotRow) -> Option<String> {
    let said: Vec<String> = [&record.key_missing, &record.vault_missing]
        .into_iter()
        .flatten()
        .map(|(label, tip)| format!("{label}\n{tip}"))
        .collect();
    (!said.is_empty()).then(|| said.join("\n"))
}

/// The warning beside the name of a record whose key or password is missing: a mark, and
/// two words where the whole of them fits. The name keeps its room first; the tooltip says
/// which credential it is.
fn authentication_warning(
    record: &SnapshotRow,
    prefix: &'static str,
    metrics: Metrics,
) -> Option<Stateful<Div>> {
    let problem = authentication_problem(record)?;
    let number = record.number;
    let id = format!("{prefix}.warning.{number}");
    let icon = metrics.small_icon_size();
    let line = (metrics.caption_size() * ROW_LINE_HEIGHT).max(icon);
    let words = copy::import_for(copy::Locale::current()).credential_missing;
    let mut warning = div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        // One line high: words that do not fit whole wrap under the mark and are clipped,
        // so they are never cut in the middle.
        .flex()
        .flex_wrap()
        .content_start()
        .gap_x(metrics.space(spacing::HALF))
        .h(line)
        .min_w(icon)
        .overflow_hidden()
        .tooltip(components::tooltip(problem))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(line)
                .child(icons::icon(Icon::AlertTriangle, icon, Tone::Warning.text())),
        )
        .child(
            div()
                .debug_selector(move || format!("{prefix}.warning.words.{number}"))
                .flex()
                .flex_none()
                .items_center()
                .h(line)
                .whitespace_nowrap()
                .text_size(metrics.caption_size())
                .font_weight(metrics.medium_weight())
                .text_color(Tone::Warning.text())
                .child(components::line_text(words)),
        );
    warning.style().flex_shrink = Some(WARNING_SHRINK);
    Some(warning)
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
        .child(star_icon(favorite, metrics))
}

fn star_icon(favorite: bool, metrics: Metrics) -> impl IntoElement {
    icons::icon(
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
    )
}
