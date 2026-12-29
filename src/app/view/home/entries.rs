//! The grid the hosts page and the vault list their records in: cards of one height, one to
//! four side by side.
//!
//! The list under it is a `uniform_list` whose item is one line of cards, so it still
//! builds only what is on screen. Records are read from left to right and then down, and
//! every index here is a record's place in that order.
use super::*;

/// The narrowest an entry becomes before the page has one column fewer, before zoom: room
/// for a name with its address, the time and the commands.
const ENTRY_MIN_WIDTH: f32 = 340.0;

/// The most entries side by side.
const ENTRY_MAX_COLUMNS: usize = 4;

/// The room between the cards and the edge that clips the list, for their shadow.
const ENTRY_INSET: f32 = spacing::HAIRLINE;

/// The same at the end of a line, which holds the scrollbar clear of the cards.
const ENTRY_INSET_END: f32 = spacing::BASE;

/// The space between two entries, in both directions.
fn entry_gap(metrics: Metrics) -> Pixels {
    metrics.space(spacing::SNUG)
}

/// How many entries stand side by side in `width`.
pub(in crate::app::view) fn entry_columns(width: Pixels, metrics: Metrics) -> usize {
    let gap = entry_gap(metrics);
    (1..=ENTRY_MAX_COLUMNS)
        .rev()
        .find(|columns| {
            #[allow(clippy::cast_precision_loss)]
            let columns = *columns as f32;
            metrics.scale(ENTRY_MIN_WIDTH) * columns + gap * (columns - 1.0) <= width
        })
        .unwrap_or(1)
}

/// The height of one item of the list: a line of cards and the space under it.
pub(in crate::app::view) fn entry_line_height(card_height: Pixels, metrics: Metrics) -> Pixels {
    card_height + entry_gap(metrics)
}

/// What clips the list. It reaches a little out of the page's column, so that the cards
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

/// One item of the list: up to `columns` cards of one width. A line that is not full keeps
/// the places of the missing ones.
pub(in crate::app::view) fn entry_line(
    cards: impl IntoIterator<Item = AnyElement>,
    columns: usize,
    card_height: Pixels,
    metrics: Metrics,
) -> AnyElement {
    let mut cards = cards.into_iter();
    div()
        .flex()
        .w_full()
        .h(entry_line_height(card_height, metrics))
        .pl(metrics.space(ENTRY_INSET))
        .pr(metrics.space(ENTRY_INSET_END))
        .gap(entry_gap(metrics))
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

/// Where the keyboard opens the menu of the record at `place`: just under its card, or at
/// the edge of the list when the card was scrolled away.
pub(in crate::app::view) fn entry_menu_position(
    scroll: &gpui::UniformListScrollHandle,
    place: usize,
    columns: usize,
    card_height: Pixels,
    metrics: Metrics,
) -> Point<Pixels> {
    let list = scroll.0.borrow().base_handle.clone();
    let (area, offset) = (list.bounds(), list.offset());
    let gap = entry_gap(metrics);
    let inside = area.size.width - metrics.space(ENTRY_INSET) - metrics.space(ENTRY_INSET_END);
    #[allow(clippy::cast_precision_loss)]
    let (line, column, columns) = (
        (place / columns) as f32,
        (place % columns) as f32,
        columns as f32,
    );
    let stride = (inside + gap) / columns;
    let below =
        area.top() + offset.y + entry_line_height(card_height, metrics) * line + card_height;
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
