//! The one table the process, port, container and service tabs share (R3): a line of
//! controls, and a card with a quiet heading, rows one line high, the chosen row's details
//! under it on the same fill, and commands that wait until a row matters.

use super::*;
use crate::app::components::{Attention, ControlState, ROW_GROUP, RevealedActions};

/// The most one fact of a row's details takes before it is cut.
const FACT_MAX_WIDTH: f32 = 220.0;

/// The width of a state word with its mark.
pub(super) const COL_WORD_WIDTH: f32 = 90.0;

/// What a detail without a value says.
pub(super) const MISSING: &str = "–";

/// The width from which the search and the choices of a tab share one line. Under it the
/// choices take a line of their own.
const ONE_LINE_WIDTH: f32 = 600.0;

/// The column of a tab: its toolbar, its notices and its table, one under another.
pub(super) fn page(selector: &'static str, metrics: Metrics) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .pt(metrics.space(spacing::HAIRLINE))
        .pb(metrics.roomy(spacing::SNUG, spacing::LOOSE))
        .gap(metrics.space(spacing::SNUG))
}

/// One block of a tab, on the panel's margin.
pub(super) fn margin(metrics: Metrics) -> Div {
    div().flex_none().min_w_0().px(metrics.space(spacing::SNUG))
}

/// The one line of controls above a table, in a monitor `width` wide: the search, then the
/// choices. A panel too narrow for both gives the choices a line of their own.
pub(super) fn toolbar(
    search: Option<AnyElement>,
    choices: Vec<AnyElement>,
    width: Pixels,
    metrics: Metrics,
) -> Div {
    let room = width - metrics.space(spacing::SNUG) * 2.0;
    let choices = if on_one_line(width, metrics) || choices.is_empty() {
        choices
    } else {
        vec![
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .w(room)
                .min_w_0()
                .gap(metrics.space(spacing::NARROW))
                .children(choices)
                .into_any_element(),
        ]
    };
    margin(metrics).child(components::filter_bar(search, choices, metrics))
}

/// Whether a monitor `width` wide has one line for the search and the choices.
pub(super) fn on_one_line(width: Pixels, metrics: Metrics) -> bool {
    width >= metrics.scale(ONE_LINE_WIDTH)
}

/// The card with the heading and the rows under it. It is as tall as its rows, up to the
/// room there is; then the rows scroll under the heading.
pub(super) fn frame(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_initial()
        .min_w_0()
        .min_h_0()
        .px(metrics.space(spacing::SNUG))
}

/// The card inside a [`frame`].
pub(super) fn card(metrics: Metrics) -> Div {
    components::table_card(metrics)
        .flex_initial()
        .min_h_0()
        .debug_selector(|| "monitor.table".to_owned())
}

/// The scrolled rows of a table that is not virtual.
pub(super) fn rows(id: &'static str, scroll: &gpui::ScrollHandle) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .flex_initial()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
}

pub(super) fn heading(metrics: Metrics) -> Div {
    components::table_head(metrics)
}

/// The same box in the heading and in every row, so a column keeps its edges.
pub(super) fn cell(width: Option<f32>, metrics: Metrics) -> Div {
    components::table_cell(width, metrics)
}

/// The heading of a column of shares, over the figures of [`share`].
pub(super) fn share_heading(label: impl Into<SharedString>, width: f32, metrics: Metrics) -> Div {
    cell(Some(width), metrics)
        .text_right()
        .pr(metrics.space(spacing::NARROW))
        .child(label.into())
}

/// A share of the processor or the memory over its bar, or a dash.
pub(super) fn share(percent: Option<f32>, hue: theme::Token, width: f32, metrics: Metrics) -> Div {
    match percent.filter(|value| value.is_finite() && *value >= 0.0) {
        Some(value) => components::value_bar(
            format_percent(Some(value), MISSING),
            value / 100.0,
            hue,
            width,
            metrics,
        ),
        None => cell(Some(width), metrics)
            .text_right()
            .pr(metrics.space(spacing::NARROW))
            .child(components::no_value()),
    }
}

/// A text cell, or a dash where the host reported nothing.
pub(super) fn text(value: &str, width: Option<f32>, metrics: Metrics) -> Div {
    let cell = cell(width, metrics);
    if value.trim().is_empty() {
        cell.child(components::no_value())
    } else {
        cell.child(value.to_owned())
    }
}

/// A right-aligned figure, or a dash.
pub(super) fn figure(value: Option<String>, width: f32, metrics: Metrics) -> Div {
    match value {
        Some(value) => components::table_figure(value, width, metrics),
        None => cell(Some(width), metrics)
            .text_right()
            .child(components::no_value()),
    }
}

/// What a row is called: the one cell in the primary ink.
pub(super) fn name(text: String, metrics: Metrics) -> Div {
    cell(None, metrics)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(text)
}

/// The column of the states, a step away from the figures before it.
pub(super) fn state_cell(metrics: Metrics) -> Div {
    cell(Some(COL_WORD_WIDTH), metrics).pl(metrics.space(spacing::NARROW))
}

/// A state told by its mark and its word.
pub(super) fn state(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    state_cell(metrics)
        .overflow_hidden()
        .child(monitor_state_label(label, tone, metrics))
}

/// A row of the table. The chosen one lies on the fill it shares with its details, which
/// [`slot`] draws, and keeps only its mark.
pub(super) fn row(selected: bool, metrics: Metrics) -> Div {
    let row = if selected {
        components::table_row(ControlState::Selected, metrics).bg(theme::clear())
    } else {
        components::table_row(ControlState::Resting, metrics)
    };
    row.cursor_pointer()
}

/// The fill a chosen row and its details stand on together.
pub(super) fn chosen(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .rounded(metrics.radius_medium())
        .bg(theme::swatch(palette::SURFACE_SELECTED))
}

/// A row with its details, so the list counts them as one item and the keyboard and the
/// scrolling agree on every index.
pub(super) fn slot(row: impl IntoElement, details: Option<Div>, metrics: Metrics) -> Div {
    match details {
        Some(details) => chosen(metrics).child(row).child(details),
        None => div().flex().flex_col().flex_none().min_w_0().child(row),
    }
}

/// What a chosen row says and offers. Every command a row reveals is here in words.
pub(super) fn details(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
        .px(metrics.space(spacing::SNUG))
        .pt(metrics.space(spacing::HAIRLINE))
        .pb(metrics.space(spacing::SNUG))
        .text_size(metrics.caption_size())
}

/// The commands of a chosen row: the ordinary ones, and apart from them at the far end
/// those that stop or remove something.
pub(super) fn commands(
    ordinary: Vec<AnyElement>,
    dangerous: Vec<AnyElement>,
    metrics: Metrics,
) -> Div {
    // One line of loose buttons, not two groups that wrap by themselves: the height of a
    // wrapped group inside a wrapped line is not counted.
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::NARROW))
        .pt(metrics.space(spacing::HAIRLINE))
        .children(ordinary)
        .when(!dangerous.is_empty(), |row| {
            row.child(div().flex_1().min_w(metrics.space(spacing::SNUG)))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::NARROW))
                        .debug_selector(|| "monitor.commands.dangerous".to_owned())
                        .children(dangerous),
                )
        })
}

/// Named values side by side, each on one line with the whole of it in a tooltip.
pub(super) fn facts(
    prefix: &'static str,
    pairs: impl IntoIterator<Item = (&'static str, String)>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .min_w_0()
        .gap_x(metrics.space(spacing::BASE))
        .gap_y(metrics.space(spacing::HAIRLINE))
        .children(pairs.into_iter().enumerate().map(|(index, (key, value))| {
            let ink = if value == MISSING {
                palette::TEXT_PLACEHOLDER
            } else {
                palette::TEXT_PRIMARY
            };
            div()
                .flex()
                .flex_none()
                .max_w_full()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(key),
                )
                .child(
                    div()
                        .id((prefix, index))
                        .debug_selector(move || format!("{prefix}.{index}"))
                        .min_w_0()
                        .max_w(metrics.scale(FACT_MAX_WIDTH))
                        .truncate()
                        .tooltip(components::tooltip(value.clone()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(ink))
                        .child(value),
                )
        }))
}

/// A row's most used commands, over its right end and quiet until it is pointed at or
/// the keyboard is on one of them (ADR-2). A press between them stays with them. A chosen
/// row has them in its details instead, where they hide none of its figures.
pub(super) fn quick(
    name: String,
    commands: impl IntoIterator<Item = AnyElement>,
    metrics: Metrics,
) -> Div {
    div()
        .absolute()
        .right(metrics.space(spacing::NARROW))
        .top_0()
        .bottom_0()
        .flex()
        .items_center()
        .child(RevealedActions::new(
            name.clone(),
            ROW_GROUP,
            Attention::default(),
            div().child(
                div()
                    .id(SharedString::from(format!("{name}.commands")))
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::CARD))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .children(commands),
            ),
        ))
}
