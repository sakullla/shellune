//! The minimalist list and optional spacious 2–3 column grid used by the hosts page
//! and the vault (R2).
//!
//! The list under it is a `uniform_list` whose item is one line of entries, so it still
//! builds only what is on screen. Records are read from left to right and then down, and
//! every index here is a record's place in that order.
use super::*;

/// The room between the entries and the edge that clips the list.
const ENTRY_INSET: f32 = spacing::HAIRLINE;

/// The same at the end of a line, which holds the scrollbar clear of the entries.
const ENTRY_INSET_END: f32 = spacing::BASE;

/// The space between two entries: generous `16px` (`SPACIOUS_GRID_GAP`) in spacious
/// grid mode and a quiet hairline step between borderless list rows (R2).
fn entry_gap_for(columns: usize, metrics: Metrics) -> Pixels {
    if columns > 1 {
        metrics.space(components::SPACIOUS_GRID_GAP)
    } else {
        metrics.space(spacing::HAIRLINE)
    }
}

/// How many entries stand side by side in `width` in spacious grid mode (`1..=3`, R2).
pub(in crate::app::view) fn entry_columns(width: Pixels, metrics: Metrics) -> usize {
    components::spacious_grid_columns(width, metrics)
}

/// The height of one item of the list in single-column mode.
pub(in crate::app::view) fn entry_line_height(card_height: Pixels, metrics: Metrics) -> Pixels {
    entry_line_height_for(card_height, 1, metrics)
}

/// The height of one item of the list: a line of `columns` entries and the space under it.
pub(in crate::app::view) fn entry_line_height_for(
    card_height: Pixels,
    columns: usize,
    metrics: Metrics,
) -> Pixels {
    card_height + entry_gap_for(columns, metrics)
}

/// What clips the list. It reaches a little out of the page's column, so that the entries
/// themselves line up with the title and the search.
pub(in crate::app::view) fn entry_list_frame(metrics: Metrics) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_w_0()
        .ml(-metrics.space(ENTRY_INSET))
        .mr(-metrics.space(ENTRY_INSET_END))
        .overflow_hidden()
}

/// One item of the list: up to `columns` entries of one width. A line that is not full keeps
/// the places of the missing ones.
pub(in crate::app::view) fn entry_line(
    cards: impl IntoIterator<Item = AnyElement>,
    columns: usize,
    card_height: Pixels,
    metrics: Metrics,
) -> AnyElement {
    let mut cards = cards.into_iter();
    let gap = entry_gap_for(columns, metrics);
    div()
        .flex()
        .w_full()
        .h(entry_line_height_for(card_height, columns, metrics))
        .pl(metrics.space(ENTRY_INSET))
        .pr(metrics.space(ENTRY_INSET_END))
        .gap(gap)
        .children((0..columns).map(|_| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .children(cards.next())
        }))
        .into_any_element()
}

/// Where the keyboard opens the menu of the record at `place`: just under its entry, or at
/// the edge of the list when the entry was scrolled away.
pub(in crate::app::view) fn entry_menu_position(
    scroll: &gpui::UniformListScrollHandle,
    place: usize,
    columns: usize,
    card_height: Pixels,
    metrics: Metrics,
) -> Point<Pixels> {
    let list = scroll.0.borrow().base_handle.clone();
    let (area, offset) = (list.bounds(), list.offset());
    let gap = entry_gap_for(columns, metrics);
    let inside = area.size.width - metrics.space(ENTRY_INSET) - metrics.space(ENTRY_INSET_END);
    #[allow(clippy::cast_precision_loss)]
    let (line, column, columns_f) = (
        (place / columns) as f32,
        (place % columns) as f32,
        columns as f32,
    );
    let stride = (inside + gap) / columns_f;
    let below = area.top()
        + offset.y
        + entry_line_height_for(card_height, columns, metrics) * line
        + card_height;
    gpui::point(
        area.left() + metrics.space(ENTRY_INSET) + stride * column + metrics.space(spacing::LOOSE),
        below.clamp(area.top(), area.bottom().max(area.top())),
    )
}

/// One press of an arrow key over the entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum EntryStep {
    Up,
    Down,
    Left,
    Right,
}

impl EntryStep {
    /// The step an arrow key asks for.
    pub(in crate::app::view) fn of_key(key: &str) -> Option<Self> {
        match key {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    /// Whether the step goes towards the start of the list.
    pub(in crate::app::view) const fn is_back(self) -> bool {
        matches!(self, Self::Up | Self::Left)
    }

    /// Where the step leads from the entry at `place` of `count`, or `None` at the edge it
    /// goes towards. Down into a line that is too short ends on its last entry.
    pub(in crate::app::view) fn from(
        self,
        place: usize,
        count: usize,
        columns: usize,
    ) -> Option<usize> {
        let last = count.checked_sub(1)?;
        match self {
            Self::Left => place.checked_sub(1),
            Self::Right => (place < last).then_some(place + 1),
            Self::Up => place.checked_sub(columns),
            Self::Down => (place / columns < last / columns).then(|| (place + columns).min(last)),
        }
    }

    /// The step by one entry in the same direction.
    pub(in crate::app::view) const fn by_one(self) -> Self {
        if self.is_back() {
            Self::Left
        } else {
            Self::Right
        }
    }
}
