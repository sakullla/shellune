//! The one table the process, port, container and service tabs share (R7): a quiet
//! heading, rows one line high, the chosen row's details under it, and commands that
//! wait until a row matters.

use super::*;
use crate::app::components::{Attention, ControlState, ROW_GROUP, RevealedActions};

/// The most one fact of a row's details takes before it is cut.
const FACT_MAX_WIDTH: f32 = 220.0;

/// The width of a state word with its mark.
pub(super) const COL_WORD_WIDTH: f32 = 80.0;

/// The column of a tab: its toolbar and notices keep the panel's margin, while the rows
/// reach nearly to its edges so that their words line up with the toolbar's.
pub(super) fn page(selector: &'static str, metrics: Metrics) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .py(metrics.space(spacing::TIGHT))
        .gap(metrics.space(spacing::TIGHT))
}

/// One block above the table, on the panel's margin.
pub(super) fn margin(metrics: Metrics) -> Div {
    div().flex_none().min_w_0().px(metrics.space(spacing::SNUG))
}

/// The heading and the rows under it, as one block.
pub(super) fn frame(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .px(metrics.space(spacing::HAIRLINE))
}

pub(super) fn heading(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
        .px(metrics.space(spacing::SNUG))
        .min_h(metrics.hit_target())
        .mb(metrics.space(spacing::HALF))
        .border_b_1()
        .border_color(theme::swatch(palette::BORDER_SUBTLE))
        .whitespace_nowrap()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
}

/// The same box in the heading and in every row, so a column keeps its edges.
pub(super) fn cell(width: Option<f32>, metrics: Metrics) -> Div {
    let cell = div().min_w_0().truncate();
    match width {
        Some(width) => cell.flex_none().w(metrics.scale(width)),
        None => cell.flex_1(),
    }
}

/// A right-aligned figure.
pub(super) fn figure(text: String, width: f32, metrics: Metrics) -> Div {
    cell(Some(width), metrics)
        .text_right()
        .font_family(crate::app::terminal::monospace_family())
        .child(text)
}

/// What a row is called: the one cell in the primary ink.
pub(super) fn name(text: String, metrics: Metrics) -> Div {
    cell(None, metrics)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(text)
}

/// A state told by its mark and its word.
pub(super) fn state(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .w(metrics.scale(COL_WORD_WIDTH))
        .overflow_hidden()
        .child(monitor_state_label(label, tone, metrics))
}

pub(super) fn row(selected: bool, metrics: Metrics) -> Div {
    components::compact_row_frame(
        if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        },
        false,
        metrics,
    )
    .cursor_pointer()
    .text_size(metrics.caption_size())
    .text_color(theme::swatch(palette::TEXT_SECONDARY))
}

/// A row with its details, so the list counts them as one item and the keyboard and the
/// scrolling agree on every index.
pub(super) fn slot(row: impl IntoElement, details: Option<Div>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .child(row)
        .children(details)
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
        .pt(metrics.space(spacing::TIGHT))
        .pb(metrics.space(spacing::NARROW))
        .mb(metrics.space(spacing::TIGHT))
        .text_size(metrics.caption_size())
}

/// The commands of a chosen row, starting on the words' edge.
pub(super) fn commands(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .ml(-metrics.space(spacing::TIGHT))
        .gap(metrics.space(spacing::HAIRLINE))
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
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(value),
                )
        }))
}

/// A row's most used commands, over its right end and quiet until it is pointed at or
/// the keyboard is on one of them (ADR-2). A press between them stays with them. A chosen
/// row has them in its details instead, where they hide none of its figures. `floor` is
/// what the rows stand on.
pub(super) fn quick(
    name: String,
    floor: theme::Token,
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
                    .bg(theme::swatch_over(palette::SURFACE_HOVER, floor))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .children(commands),
            ),
        ))
}
