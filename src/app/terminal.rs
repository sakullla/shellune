//! The local terminal pane: the grid a shell writes into and everything the user
//! does to it (R2, R8).
//!
//! The pane is a thin GPUI layer over two render-independent pieces: a
//! [`TerminalCore`] that owns the parsed grid and a [`LocalSession`] that owns the
//! real shell process. What lives here is the translation between those and the
//! window — layout, colours, the caret, mouse mapping, clipboard shortcuts and
//! input-method composition.
//!
//! Three behaviours are deliberate:
//!
//! * text arrives through the input-method path, never from key presses, so a
//!   Chinese input method composes before anything is sent and no letter is typed
//!   twice;
//! * a failed write, a closed PTY or an abnormal exit becomes a state the pane
//!   reports, so nothing keeps looking like a live shell after it stopped;
//! * resizing measures the real element bounds and then tells the grid and the PTY
//!   the same character size.

use std::borrow::Cow;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, DispatchPhase, ElementInputHandler,
    EntityInputHandler, FocusHandle, FontWeight, KeyDownEvent, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, ScrollDelta, ScrollWheelEvent,
    SharedString, Size, UTF16Selection, WeakEntity, Window, canvas, div, point, px, uniform_list,
};
use std::ops::Range;

use shellune_core::{
    EventTag, LocalShell, LocalShellKind, SessionFailure, TerminalMode, program_title_in_limits,
};
use shellune_ssh::{
    AgentForwardStatus, ChainEvent, ChainSession, RemoteEvent, RemoteSession, SharedSshTransport,
    ShellSession, X11Status,
};
use shellune_terminal::blocks::CommandBlockMeta;
use shellune_terminal::core::{HistoryPosition, LineAnchor, SearchAnchor, SearchOptions};
use shellune_terminal::highlight::{LinkRefusal, is_openable_http_url, osc8_target_allowed};
use shellune_terminal::shell::ShellEnvironmentNote;
use shellune_terminal::{
    BlockFilter, BlockStatus, CellSize, CommandBlock, CommandBlockId, CopyPart, CursorShape,
    DetectedLink, ExitReport, GridSize, Key, KeyModifiers, LocalSession, MouseAction,
    MouseButton as TerminalMouseButton, MouseModifiers, PtyEvent, RenderedCell, RerunCheck, Rgb,
    SelectionType, ShownPalette, Side, Snapshot, TermMode, TerminalCore, TerminalEffects,
    encode_alternate_scroll, encode_key, encode_mouse, encode_paste, encode_text, grid_for,
    mouse_reporting, palette, paste_needs_confirmation, sanitize_font_size, step_font_size,
};
use shellune_terminal::{
    FinishedCommand, LinkKind, LogFormat, LogReport, ProgramNotice, SessionLog,
};

use crate::app::actions::{TerminalCopy, TerminalPaste, TerminalSearch};
use crate::app::components;
use crate::app::copy::Locale;
use crate::app::glyphs;
use crate::app::icons::Icon;
use crate::app::keymap::{
    TerminalContextMenu, TerminalFocusBlocks, TerminalFontDecrease, TerminalFontIncrease,
    TerminalFontReset, TerminalInlineAi, TerminalJumpBottom, TerminalToolsMenu,
};
use crate::app::serial::{
    CloseReport, NewlineFormat, PortScan, SerialLink, SerialPane, SerialTarget, describe_for,
};
use crate::app::theme::{self, Metrics, Tone, palette as shell_palette, radius, spacing};

/// ZMODEM and trzsz in the pane's stream: the detection hook, the input barrier and
/// the strip above the grid (R8).
pub(crate) mod inband;
pub(crate) mod inline_ai;
pub(crate) mod window_search;

/// How often the pane looks for output from the shell.
///
/// Output is coalesced rather than drawn byte by byte: a program that writes
/// thousands of small chunks must not force thousands of frames, and 12ms is below
/// the point where typing feels delayed.
pub const OUTPUT_POLL_INTERVAL: Duration = Duration::from_millis(12);

/// Let a busy SSH pane consume several transport batches before repainting. Check
/// the deadline between batches so keyboard and window events still get a turn.
const SSH_DRAIN_BUDGET: Duration = Duration::from_millis(8);

/// How often a live serial pane refreshes CTS/DSR/DCD/RI modem input status lines.
const SERIAL_MODEM_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// The least time between two recounts of the find bar's matches caused by output.
///
/// A continuous log stream must not rescan all scrollback on every chunk; edits to the
/// query still recount at once (R5).
pub const OUTPUT_SEARCH_INTERVAL: Duration = Duration::from_millis(100);

/// How close two measured lengths of the bar must be, in pixels, to count as the
/// same: layout rounding moves an edge by a fraction of a pixel between frames, and
/// that must not ask for another frame.
const LAYOUT_SLACK: f32 = 0.5;

/// The narrowest the session slot of the terminal bar becomes, in logical pixels
/// before zoom: its mark, the whole name of its kind and the arrow after it (R1).
const SESSION_SLOT_MIN_WIDTH: f32 = 96.0;

/// The largest share of the bar that [`SESSION_SLOT_MIN_WIDTH`] claims: in the narrowest
/// panes of a split the session's menu has to stay whole beside it.
const SESSION_SLOT_MIN_SHARE: f32 = 0.45;

/// The tallest the search results panel grows, in logical pixels before zoom, and the
/// floor it keeps at every text size.
const SEARCH_PANEL_MAX_HEIGHT: f32 = 180.0;

/// The ceiling on the search results panel at large text, so the grid stays readable
/// behind it.
const SEARCH_PANEL_MAX_HEIGHT_CAP: f32 = 260.0;

/// The narrowest the search query field becomes once it holds a query.
const SEARCH_QUERY_MIN_WIDTH: f32 = 80.0;
/// The widest the find bar's query field grows on a wide pane.
const SEARCH_FIELD_MAX_WIDTH: f32 = 360.0;
const SEARCH_COMPACT_BREAKPOINT: f32 = 700.0;
const SEARCH_HINT_MIN_WIDTH: f32 = 38.0;

/// The width of the return-to-bottom pill's edge, on each side.
const PILL_BORDER_WIDTH: f32 = 1.0;

/// The gap between the pieces of the return-to-bottom pill, before zoom.
const PILL_GAP: f32 = spacing::HAIRLINE + 2.0;

/// The pane width below which overlay hints use the narrow layout.
const OVERLAY_NARROW_PANE_WIDTH: f32 = 420.0;

/// The smallest width of a wrapping detail action before zoom.
const DETAIL_ACTION_MIN_WIDTH: f32 = 64.0;

/// Where the tools menu is anchored when a capture installs it before the first
/// measured frame, in logical pixels.
#[cfg(feature = "ui-capture")]
const CAPTURE_TOOLS_MENU_X: f32 = 320.0;
/// The vertical half of that pre-measure capture anchor.
#[cfg(feature = "ui-capture")]
const CAPTURE_TOOLS_MENU_Y: f32 = 240.0;

/// The soft ring outside the search query field while it has the keyboard.
const SEARCH_FOCUS_HALO: f32 = 2.0;

/// Height of one command block row, in logical pixels before zoom. The row list is
/// virtualized at this fixed height, so the cost of a frame follows the viewport,
/// not the block count (R5).
const BLOCK_ROW_HEIGHT: f32 = 30.0;

/// The tallest the virtualized block rows grow before the list scrolls inside itself.
const BLOCK_LIST_MAX_HEIGHT: f32 = 150.0;

/// The tallest the details area's retained output grows before it scrolls locally.
const BLOCK_OUTPUT_MAX_HEIGHT: f32 = 96.0;

/// The gap between the scroll position thumb and the grid's right edge.
const SCROLL_THUMB_INSET: f32 = 2.0;

/// The margin between the terminal's frame and its grid, in logical pixels before
/// zoom: wider at the start of a line than at its end, where the scrollback thumb
/// lives, and a little more above the first row than below the last. The frame draws
/// it and the overlay layout measures with it, so the two never disagree.
const GRID_MARGIN_LEFT: f32 = spacing::BASE;
const GRID_MARGIN_RIGHT: f32 = spacing::TIGHT;
const GRID_MARGIN_TOP: f32 = spacing::SNUG;
const GRID_MARGIN_BOTTOM: f32 = spacing::TIGHT;

/// The width of the scroll position thumb.
const SCROLL_THUMB_WIDTH: f32 = 4.0;

/// The width of the scroll position thumb when pointed at.
const SCROLL_THUMB_HOVER_WIDTH: f32 = 6.0;

/// Hit-target width of the interactive scrollbar track along the right edge.
const SCROLL_TRACK_WIDTH: f32 = 12.0;

/// The height of the top-center hover strip that reveals focus mode's exit control.
///
/// The window and the terminal both need this one number: the window draws the strip,
/// and the terminal's floating controls stay below it instead of passing under an
/// invisible hit target (R4).
pub(crate) const FOCUS_EXIT_BAR_HEIGHT: f32 = 34.0;

/// Which horizontal edge of the terminal the find/block panel is floating on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OverlayPanelSide {
    /// The panel is anchored to the bottom edge of the terminal's grid frame.
    #[default]
    Bottom,
    /// The panel is anchored below the top edge (and below the focus exit strip).
    Top,
}

/// A logical rectangle in the coordinate space of the terminal's grid frame.
///
/// The layout calculation deliberately uses plain floats rather than GPUI elements:
/// it can therefore be exhaustively tested without a window and the render path only
/// applies the edge and offset it is handed (R4).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct OverlayRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl OverlayRect {
    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }
}

/// How much of the return-to-bottom pill is drawn, widest first (R1).
///
/// The pill gives way one piece at a time: the key first, then the longer words, and
/// finally the short words are cut. The arrow and the line count are never given up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PillStep {
    /// The words, the line count and the key.
    Full,
    /// The words and the line count.
    NoShortcut,
    /// The short words and the line count.
    Short,
    /// The short words cut to the room left, and the whole line count.
    Cut,
}

/// The return-to-bottom pill's text and the width each [`PillStep`] needs, measured
/// by the window's own text system in the face it is drawn in (R1).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScrollPill {
    /// The words of the full step: with "new output" while output waits below.
    pub words: &'static str,
    /// The short words.
    pub short: &'static str,
    /// The line count, drawn whole after the words.
    pub lines: String,
    /// The key that does the same, when one is bound.
    pub shortcut: Option<String>,
    /// Whether output arrived since the view left the bottom.
    pub unseen: bool,
    /// The width of the [`PillStep::Full`], [`PillStep::NoShortcut`] and
    /// [`PillStep::Short`] steps, edges and padding included.
    pub widths: [f32; 3],
}

impl ScrollPill {
    /// The width the pill asks of the overlay layout: everything drawn.
    pub fn natural_width(&self) -> f32 {
        self.widths[0]
    }

    /// The widest step that fits `room`; the cut step when none does.
    pub fn step(&self, room: f32) -> PillStep {
        [PillStep::Full, PillStep::NoShortcut, PillStep::Short]
            .into_iter()
            .zip(self.widths)
            .find(|(_, width)| *width <= room + LAYOUT_SLACK)
            .map_or(PillStep::Cut, |(step, _)| step)
    }
}

/// Everything the terminal overlay layout needs, already scaled for the current text size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OverlayLayoutInput {
    /// Width and height of the grid frame the floating elements sit in.
    pub width: f32,
    pub height: f32,
    /// Whether the find/block panel is drawn, its height before small-pane capping,
    /// and the side it was last drawn on. Keeping the side in the input gives the
    /// panel hysteresis: it changes only because the current match would be covered.
    pub panel_visible: bool,
    pub panel_height: f32,
    pub panel_side: OverlayPanelSide,
    /// Visible row of the current match, if there is one, and the height of that row.
    /// Rows are counted inside the grid, which starts `grid_top` below the frame's top
    /// because the frame's padding is part of the coordinate space the overlays use.
    pub current_match_row: Option<f32>,
    /// Horizontal span of the current match in the frame's coordinates, as the hit's
    /// bytes map onto grid columns. `None` while a row is present means the span could
    /// not be mapped and the row is treated conservatively as full width.
    pub current_match_span: Option<(f32, f32)>,
    pub row_height: f32,
    pub grid_top: f32,
    /// The scroll-to-bottom pill and its measured/conservative size.
    pub pill_visible: bool,
    pub pill_width: f32,
    pub pill_height: f32,
    /// Whether a link target hint is present and how tall it is.
    pub link_hint_visible: bool,
    pub link_hint_height: f32,
    /// Whether the failed-command hint is present and how tall it is (R2).
    pub failure_hint_visible: bool,
    pub failure_hint_height: f32,
    /// Focus mode reserves the top hover strip and the bottom-right exit control.
    pub focus_mode: bool,
    pub focus_exit_height: f32,
    pub bottom_exit_height: f32,
    /// The standard floating inset, already scaled.
    pub inset: f32,
    /// Whether this is a narrow pane. The same rules apply there; the input is kept
    /// explicit so the combinations are tested rather than inferred from one width.
    pub narrow: bool,
}

/// The edges and offsets chosen for the terminal's floating elements.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OverlayLayout {
    pub panel: Option<OverlayRect>,
    pub pill: Option<OverlayRect>,
    pub link_hint: Option<OverlayRect>,
    /// The failed-command hint, in the strip reserved under the grid (R2); the panel,
    /// the pill and the link hint are laid out above it.
    pub failure_hint: Option<OverlayRect>,
    /// The reserved focus strip, exposed so the exhaustive unit test measures it too;
    /// the window itself owns and draws that strip in production.
    #[cfg_attr(not(test), allow(dead_code))]
    pub focus_exit: Option<OverlayRect>,
    pub panel_side: OverlayPanelSide,
    /// Distance from the grid frame's bottom edge to a bottom panel. This is zero in
    /// the regular layout and the focus-exit control's clearance in focus mode.
    pub panel_bottom_inset: f32,
    /// Distance from the grid frame's right edge to the pill's right edge. This is the
    /// standard inset at the pill's resting position and grows when the pill slides
    /// left to uncover the current search match.
    pub pill_right_inset: f32,
}

/// The strip the failed-command hint takes from the bottom of the grid frame, or
/// `None` when the frame is too short to give it up (R2).
///
/// The hint does not float over the terminal: while it is shown the grid is laid out
/// above this strip, so the last output line and the prompt the next command is
/// typed on stay readable. The strip holds the hint, the inset under it (with focus
/// mode's exit control below that) and the gap between the hint and the grid. It is
/// granted only while at least half of the frame remains for the terminal; a pane
/// shorter than that keeps its rows and draws no hint.
pub(crate) fn failure_hint_strip(
    frame_height: f32,
    hint_height: f32,
    inset: f32,
    focus_mode: bool,
    bottom_exit_height: f32,
) -> Option<f32> {
    let inset = inset.max(0.0);
    let below = inset
        + if focus_mode {
            bottom_exit_height.max(0.0)
        } else {
            0.0
        };
    let strip = below + hint_height.max(0.0) + inset;
    (strip * 2.0 <= frame_height).then_some(strip)
}

/// Lays out the terminal overlays in the grid frame without reference to GPUI.
///
/// The bottom panel is the resting position. It changes sides only when the current
/// match's row intersects the side it is on; because the search reveals history hits
/// at the top and leaves live-screen hits where they are, both directions are needed.
/// The pill uses the edge the panel leaves free, the top pill starts below focus
/// mode's invisible exit strip, and the link hint is stacked above whatever occupies
/// the bottom lane. A pill whose resting place covers the current match slides left
/// inside its lane first, then steps above or below the match, and is omitted only
/// when a genuinely too-small frame leaves no legal position - the match a person is
/// reading is never underneath it. If a very short pane cannot fit the hint without
/// covering another control, the hint is the optional element and is omitted rather
/// than overlapped.
///
/// The failed-command hint is not one of the floating elements: it takes the strip
/// `failure_hint_strip` reserves at the bottom of the frame, the grid is laid out
/// above it, and everything else is laid out in the frame that remains.
pub(crate) fn overlay_layout(input: OverlayLayoutInput) -> OverlayLayout {
    if input.failure_hint_visible {
        let mut above = input;
        above.failure_hint_visible = false;
        let hint_height = input.failure_hint_height.max(0.0);
        let Some(strip) = failure_hint_strip(
            input.height,
            hint_height,
            input.inset,
            input.focus_mode,
            input.bottom_exit_height,
        ) else {
            return overlay_layout(above);
        };
        let inset = input.inset.max(0.0);
        let hint = OverlayRect {
            x: inset,
            y: input.height - strip + inset,
            width: (input.width - inset * 2.0).max(0.0),
            height: hint_height,
        };
        // Focus mode's exit control stands under the hint, so the frame above it
        // keeps only the ordinary bottom inset.
        above.height = input.height - strip;
        above.bottom_exit_height = 0.0;
        let mut layout = overlay_layout(above);
        layout.failure_hint = Some(hint);
        layout.panel_bottom_inset += strip;
        return layout;
    }
    let inset = input.inset.max(0.0);
    let focus_height = if input.focus_mode {
        input.focus_exit_height.max(0.0)
    } else {
        0.0
    };
    let focus_exit = input.focus_mode.then(|| OverlayRect {
        x: 0.0,
        y: 0.0,
        width: input.width.max(0.0),
        height: focus_height,
    });
    let top_reserved = focus_height + if input.focus_mode { inset } else { 0.0 };
    let bottom_reserved = if input.focus_mode {
        input.bottom_exit_height.max(0.0) + inset
    } else {
        inset
    };

    // A small pane still gets a usable panel: the cap leaves the reserved edges free
    // rather than letting the overlay become taller than the frame it floats over. In
    // focus mode the panel also rises above the bottom-right exit control. When the
    // scroll pill is present it needs the lane opposite the panel, so that lane is
    // subtracted here instead of discovered as an overlap after the fact.
    let panel_bottom_inset = if input.focus_mode {
        input.bottom_exit_height.max(0.0) + inset
    } else {
        0.0
    };
    let pill_lane = if input.pill_visible {
        input.pill_height.max(0.0) + inset
    } else {
        0.0
    };
    let available_panel = (input.height - top_reserved - panel_bottom_inset - pill_lane).max(0.0);
    let panel_height = input.panel_height.min(available_panel).max(0.0);
    let mut panel_side = if input.panel_visible {
        input.panel_side
    } else {
        OverlayPanelSide::Bottom
    };
    let panel_y = |side: OverlayPanelSide| match side {
        OverlayPanelSide::Top => top_reserved,
        // Even in a compressed frame the panel's top stays below the focus strip.
        OverlayPanelSide::Bottom => {
            (input.height - panel_bottom_inset - panel_height).max(top_reserved)
        }
    };
    // The current match is a rectangle, not just a row: the hit's bytes map onto a
    // horizontal span of grid columns, and only a span that cannot be mapped falls
    // back to the conservative full-width row. The panel spans the full width either
    // way, so its hysteresis reads the same vertical overlap it always has.
    let match_rect = input.current_match_row.map(|row| {
        let (x, width) = match input.current_match_span {
            Some((start, end)) => (start.max(0.0), (end - start).max(1.0)),
            None => (0.0, input.width.max(0.0)),
        };
        OverlayRect {
            x,
            y: input.grid_top.max(0.0) + row * input.row_height.max(1.0),
            width,
            height: input.row_height.max(1.0),
        }
    });
    if input.panel_visible
        && let Some(row_rect) = match_rect
    {
        let current = OverlayRect {
            x: 0.0,
            y: panel_y(panel_side),
            width: input.width.max(0.0),
            height: panel_height,
        };
        if current.intersects(row_rect) {
            panel_side = match panel_side {
                OverlayPanelSide::Bottom => OverlayPanelSide::Top,
                OverlayPanelSide::Top => OverlayPanelSide::Bottom,
            };
        }
    }
    let panel = input.panel_visible.then(|| OverlayRect {
        x: 0.0,
        y: panel_y(panel_side),
        width: input.width.max(0.0),
        height: panel_height,
    });

    // The pill uses the lane the panel leaves free. When it is at the top it starts
    // below focus mode's strip and below a top panel; when it is at the bottom it is
    // the first object in the bottom lane and the link hint stacks above it.
    let mut top_lane_end = top_reserved;
    if input.panel_visible && panel_side == OverlayPanelSide::Top {
        top_lane_end = top_lane_end.max(panel.map_or(0.0, |panel| panel.bottom()) + inset);
    }
    let pill_at_top = input.panel_visible && panel_side == OverlayPanelSide::Bottom;
    let pill_width = input
        .pill_width
        .min((input.width - inset * 2.0).max(0.0))
        .max(0.0);
    let pill_height = input.pill_height.max(0.0);
    let resting_y = if pill_at_top {
        top_lane_end
    } else {
        (input.height - bottom_reserved - pill_height).max(top_lane_end)
    };
    let resting_pill = OverlayRect {
        x: (input.width - inset - pill_width).max(inset),
        y: resting_y,
        width: pill_width,
        height: pill_height,
    };
    // A position the pill may take stays inside its lane horizontally, below the
    // focus strip and the reserved bottom edge, and clear of the panel, the focus
    // reservations and the current match. Edge-touching is allowed: the rectangles
    // only count an actual overlap.
    let pill_fits = |rect: OverlayRect| {
        rect.x >= inset - 0.5
            && rect.right() <= input.width - inset + 0.5
            && rect.y >= top_lane_end - 0.5
            && rect.bottom() <= input.height - bottom_reserved + 0.5
            && panel.is_none_or(|panel| !rect.intersects(panel))
            && focus_exit.is_none_or(|exit| !rect.intersects(exit))
            && match_rect.is_none_or(|row| !rect.intersects(row))
    };
    let pill = if !input.pill_visible {
        None
    } else if !match_rect.is_some_and(|row| resting_pill.intersects(row)) {
        // Nothing the pill covers holds the current match, so the resting position
        // is kept exactly as it was; a cramped frame is not a reason to move either.
        Some(resting_pill)
    } else {
        // The match is under the resting pill. Slide left inside the lane first -
        // the rows the pill hovers over stay exactly as readable as they were - then
        // step above or below the match, and finally accept that a genuinely
        // too-small frame has no honest place for the pill at all.
        let row = match_rect.unwrap_or_default();
        let candidates = [
            OverlayRect {
                x: row.x - pill_width,
                ..resting_pill
            },
            OverlayRect {
                y: row.y - pill_height,
                ..resting_pill
            },
            OverlayRect {
                y: row.bottom(),
                ..resting_pill
            },
        ];
        candidates
            .into_iter()
            .find(|candidate| pill_fits(*candidate))
    };
    let pill_right_inset = pill.map_or(inset, |pill| (input.width - pill.right()).max(0.0));
    if let Some(pill) = pill
        && pill_at_top
    {
        top_lane_end = top_lane_end.max(pill.bottom() + inset);
    }

    // Pack the bottom lane upward. Horizontal width is not enough on a narrow pane:
    // the link hint can span most of the frame while the pill sits at the right, so
    // vertical stacking is the rule whenever both are in the lane. The transient
    // link hint is omitted rather than overlapped in a pane too short.
    let mut lane_bottom = input.height - bottom_reserved;
    if input.panel_visible && panel_side == OverlayPanelSide::Bottom {
        lane_bottom = lane_bottom.min(panel.map_or(lane_bottom, |panel| panel.y) - inset);
    }
    if let Some(pill) = pill
        && !pill_at_top
    {
        lane_bottom = lane_bottom.min(pill.y - inset);
    }
    let link_hint = if input.link_hint_visible {
        let width = if input.narrow {
            input.width - inset * 2.0
        } else {
            (input.width * 0.8).min(input.width - inset * 2.0)
        }
        .max(0.0);
        let height = input.link_hint_height.max(0.0);
        let y = lane_bottom - height;
        (y >= top_lane_end && y + height <= input.height + 0.5).then_some(OverlayRect {
            x: inset,
            y,
            width,
            height,
        })
    } else {
        None
    };

    OverlayLayout {
        panel,
        pill,
        link_hint,
        failure_hint: None,
        focus_exit,
        panel_side,
        panel_bottom_inset,
        pill_right_inset,
    }
}

/// A selection a capture asked for: from the first character of one text to the last
/// character of another, as the grid shows them.
#[cfg(feature = "ui-capture")]
#[derive(Clone, Copy, Debug)]
struct CaptureSelection {
    from: &'static str,
    to: &'static str,
    kind: SelectionType,
}

/// The first and the last grid column `needle` covers in a row of cells, if the row
/// holds it. A wide character covers two columns and has one cell.
#[cfg(feature = "ui-capture")]
fn columns_of(cells: &[RenderedCell], needle: &str) -> Option<(usize, usize)> {
    let mut text = String::new();
    let mut starts = Vec::with_capacity(cells.len());
    let mut column = 0;
    for cell in cells {
        let width = cell.width.max(1);
        starts.push((text.len(), column, width));
        text.push_str(&cell.text);
        column += width;
    }
    let at = text.rfind(needle)?;
    let end = at + needle.len();
    let first = starts.iter().rev().find(|(offset, ..)| *offset <= at)?;
    let last = starts.iter().rev().find(|(offset, ..)| *offset < end)?;
    Some((first.1, last.1 + last.2 - 1))
}

/// How far the pointer moves, in pixels, before a press becomes a drag.
///
/// Below it, and inside the cell the button went down on, the press is a click: a
/// hand that shakes while clicking must not select, and copy, one character.
pub const SELECTION_DRAG_THRESHOLD: f32 = 3.0;

/// How often a drag held past the top or bottom edge scrolls the view.
pub const SELECTION_AUTOSCROLL_INTERVAL: Duration = Duration::from_millis(50);

/// The most lines one auto-scroll step moves, however far past the edge the
/// pointer is.
pub const SELECTION_AUTOSCROLL_MAX_LINES: usize = 5;

/// A left-button selection gesture the terminal handles itself.
///
/// The press only records where it was. The selection begins once the pointer
/// has moved more than [`SELECTION_DRAG_THRESHOLD`] or crossed into another cell;
/// a double or triple click, and a Shift+click, begin it at once. That is what
/// separates a click from a selection: a click selected nothing, and copying would
/// replace the user's clipboard with a character they never chose.
#[derive(Clone, Copy, Debug)]
struct SelectionDrag {
    /// Where the button went down, in window pixels.
    origin: gpui::Point<Pixels>,
    /// The cell the button went down on and the half of it the pointer was in.
    anchor: ((usize, usize), Side),
    /// The grid line the button went down on, stable across streaming output.
    anchor_line: Option<LineAnchor>,
    /// What the drag selects: characters, a block (Alt/Option), words or lines.
    kind: SelectionType,
    /// The selection has begun.
    started: bool,
    /// Where the pointer last was, which auto-scroll keeps extending to.
    pointer: gpui::Point<Pixels>,
}

/// Height of the status line under the grid.
pub const SHELL_BAR_HEIGHT: f32 = 28.0;

/// The frame of the bar under a session: its height, insets, chrome and top rule.
///
/// The bar under a terminal and the session bar drawn on its own (file view, a
/// session without a terminal) both use it, so the two never drift apart (R5). The
/// height is a minimum: taller when the window's text is larger, so the session's
/// controls are never cut off at their bottom.
pub(crate) fn session_bar_style<E: Styled>(element: E, metrics: Metrics) -> E {
    element
        .min_h(metrics.hit_target().max(metrics.scale(SHELL_BAR_HEIGHT)))
        .pl(metrics.scale(spacing::BASE - 2.0))
        .pr(metrics.scale(spacing::HAIRLINE))
        .bg(theme::swatch(shell_palette::CHROME))
        .border_t_1()
        .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.8))
}

/// What the bar's last layout measured: its own width and the width of the session's
/// middle group, which decides which of the session's controls give way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BarRoom {
    width: Option<Pixels>,
    /// The natural width of the session's controls that give way in a narrow bar.
    controls: Pixels,
    /// The width of the session's controls that always stay on the bar: its menu.
    pinned: Pixels,
    /// How many of the controls that give way wrapped off the bar's one line.
    wrapped: usize,
    /// How many controls give way.
    count: usize,
    /// Where the first of them ends; it never wraps, so a group narrower than it cuts
    /// it instead.
    first_right: Option<Pixels>,
    /// Whether the group is narrower than its first control, so none of them is whole
    /// on the bar and the group is not drawn.
    clipped: bool,
    /// How many of the controls that give way, counted from the end, were left off
    /// the bar at its last layout (R3, R9).
    hidden: usize,
}

/// The session's half of the bar under a terminal, handed in by the window for one
/// draw (R3).
pub struct SessionSlot {
    /// Where the session is: its mark, its target and its chips.
    pub left: gpui::AnyElement,
    /// The session's controls, in their order of importance: in a bar too narrow for
    /// all of them the last ones give way first, each one whole.
    pub controls: Vec<gpui::AnyElement>,
    /// The controls that never give way: the session's menu, which reaches every
    /// control the bar had no room for.
    pub pinned: Vec<gpui::AnyElement>,
}

/// The width a submenu is assumed to need when it decides which side of its row it
/// opens on, before zoom.
const SUBMENU_ROOM: f32 = 220.0;

/// A submenu's card placed beside the row that opens it (ADR-6): just past the parent
/// card's right edge, or before its left edge where the window has no room on the
/// right. `row` is where the row was drawn, in window coordinates.
///
/// The card is laid as a sibling of its parent card rather than inside it, so a parent
/// that scrolls does not clip it.
pub(crate) fn submenu_beside(
    row: gpui::Bounds<Pixels>,
    viewport: gpui::Size<Pixels>,
    panel: gpui::AnyElement,
    metrics: Metrics,
) -> gpui::AnyElement {
    // The parent card's padding and hairline lie between the row and its edge.
    let edge = metrics.scale(spacing::HAIRLINE) + px(components::HAIRLINE_WIDTH);
    let right = row.right() + edge * 2.0;
    let (corner, x) = if right + metrics.scale(SUBMENU_ROOM) <= viewport.width {
        (gpui::Corner::TopLeft, right)
    } else {
        (gpui::Corner::TopRight, row.left() - edge * 2.0)
    };
    gpui::anchored()
        .anchor(corner)
        .position(point(x, row.top() - edge))
        .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
        .child(panel)
        .into_any_element()
}

/// The child index of the font row in a tools menu: copy, the command blocks, the
/// hairline, then the font row that holds the last three tools rows.
const TOOL_FONT_CHILD: usize = 3;

/// Width of the caret in logical pixels.
const CARET_WIDTH: f32 = 2.0;

/// Font family the grid is laid out in.
///
/// A terminal needs one advance width for every cell; each platform ships its own
/// monospace face, and naming the platform's own avoids a fallback that would break
/// the column alignment.
pub fn monospace_family() -> &'static str {
    if cfg!(target_os = "windows") {
        "Cascadia Mono"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    }
}

/// Popular monospace / Nerd Font presets offered in Terminal Settings (R7).
pub const TERMINAL_FONT_PRESETS: &[&str] =
    &["JetBrains Mono", "MesloLGS NF", "Fira Code", "Maple Mono"];

/// What right-clicking inside the terminal grid does when the program did not claim
/// the mouse (R7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalRightClick {
    /// Open the terminal context menu (default).
    #[default]
    ContextMenu,
    /// Paste directly from the system clipboard (respecting paste confirmation).
    Paste,
}

impl TerminalRightClick {
    /// Every option in settings display order.
    pub const ALL: [Self; 2] = [Self::ContextMenu, Self::Paste];

    /// Preference string stored in `preferences.json`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ContextMenu => "context_menu",
            Self::Paste => "paste",
        }
    }

    /// Parses a persisted preference value (unknown values default to `ContextMenu`).
    #[must_use]
    pub fn from_id(value: &str) -> Self {
        match value {
            "paste" => Self::Paste,
            _ => Self::ContextMenu,
        }
    }
}

/// Terminal grid inner viewport padding preset (R4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TerminalPadding {
    /// Tighter padding around the terminal grid for maximum rows/columns.
    Compact,
    /// Balanced default padding.
    #[default]
    Regular,
    /// Generous breathing room around the terminal grid.
    Relaxed,
}

/// Logical pixel margins (before metrics scaling) around the terminal grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerminalGridMargins {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl TerminalPadding {
    /// All padding presets in display order.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Regular, Self::Relaxed];

    /// Stable preference identifier stored in `preferences.json`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Regular => "regular",
            Self::Relaxed => "relaxed",
        }
    }

    /// Parses a stored preference identifier into a [`TerminalPadding`].
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim() {
            "compact" => Some(Self::Compact),
            "regular" => Some(Self::Regular),
            "relaxed" => Some(Self::Relaxed),
            _ => None,
        }
    }

    /// Logical pixel margins around the terminal grid for this preset.
    #[must_use]
    pub const fn margins(self) -> TerminalGridMargins {
        match self {
            Self::Compact => TerminalGridMargins {
                left: spacing::TIGHT,
                right: spacing::HAIRLINE,
                top: spacing::NARROW,
                bottom: spacing::HAIRLINE,
            },
            Self::Regular => TerminalGridMargins {
                left: GRID_MARGIN_LEFT,
                right: GRID_MARGIN_RIGHT,
                top: GRID_MARGIN_TOP,
                bottom: GRID_MARGIN_BOTTOM,
            },
            Self::Relaxed => TerminalGridMargins {
                left: spacing::LOOSE,
                right: spacing::SNUG,
                top: spacing::WIDE,
                bottom: spacing::SNUG,
            },
        }
    }
}

/// Live personalization and clipboard policy applied to every [`TerminalPane`] (R7).
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalStyleConfig {
    /// Preferred monospace font family (e.g. a Nerd Font); `None` uses platform default.
    pub font_family: Option<String>,
    /// Optional CJK fallback font family.
    pub cjk_font_family: Option<String>,
    /// Line-height ratio (`1.0..=1.8`, default `1.25`).
    pub line_height: f32,
    /// Terminal colour scheme.
    pub scheme: theme::TerminalScheme,
    /// Default cursor shape when the running program has not overridden it.
    pub cursor_shape: CursorShape,
    /// Whether the terminal cursor blinks.
    pub cursor_blink: bool,
    /// Scrollback line limit (`1_000..=100_000`, default `10_000`).
    pub scrollback: usize,
    /// Whether mouse selection automatically copies on release (default `false`).
    pub copy_on_select: bool,
    /// Right-click action when mouse reporting is inactive (default `ContextMenu`).
    pub right_click: TerminalRightClick,
    /// Whether the font's ligatures (`liga`, `clig`, `calt`) are drawn (default `false`) (R9).
    pub ligatures: bool,
    /// Inner viewport padding preset around the terminal grid (R4).
    pub padding: TerminalPadding,
}

impl Default for TerminalStyleConfig {
    fn default() -> Self {
        Self {
            font_family: None,
            cjk_font_family: None,
            line_height: shellune_terminal::LINE_HEIGHT_RATIO,
            scheme: theme::TerminalScheme::default(),
            cursor_shape: CursorShape::Block,
            cursor_blink: true,
            scrollback: shellune_terminal::DEFAULT_SCROLLBACK,
            copy_on_select: false,
            right_click: TerminalRightClick::ContextMenu,
            ligatures: false,
            padding: TerminalPadding::Regular,
        }
    }
}

/// Result of resolving configured primary + CJK font families against installed fonts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTerminalFont {
    /// Effective primary font family (falls back to [`monospace_family`] if missing).
    pub primary: String,
    /// Ordered fallback font families (CJK fallback first, then platform monospace).
    pub fallbacks: Vec<String>,
    /// True when the user configured a primary font name that is not installed.
    pub primary_missing: bool,
    /// True when the user configured a CJK fallback font name that is not installed.
    pub cjk_missing: bool,
    /// Whether the font's ligatures are switched on (R9).
    pub ligatures: bool,
}

impl Default for ResolvedTerminalFont {
    fn default() -> Self {
        Self {
            primary: monospace_family().to_owned(),
            fallbacks: Vec::new(),
            primary_missing: false,
            cjk_missing: false,
            ligatures: false,
        }
    }
}

impl ResolvedTerminalFont {
    /// Builds a GPUI [`gpui::Font`] carrying the primary face, the fallback chain and
    /// the ligature features.
    #[must_use]
    pub fn to_gpui_font(&self) -> gpui::Font {
        let mut font = gpui::font(self.primary.clone());
        if !self.fallbacks.is_empty() {
            font.fallbacks = Some(gpui::FontFallbacks::from_fonts(self.fallbacks.clone()));
        }
        font.features = ligature_features(self.ligatures);
        font
    }
}

/// The OpenType features a terminal face is shaped with (R9).
///
/// Both states are written out: with no features at all, DirectWrite applies the
/// face's own defaults, and a face such as Cascadia Code joins `->` through `calt`
/// even though nobody asked for it. Off therefore means `liga=0, clig=0, calt=0` on
/// every platform, so a terminal draws one character per cell unless ligatures are
/// chosen.
///
/// `clig` is written as well because the vendored DirectWrite backend adds `liga`,
/// `clig` and `calt` at 1 to every non-empty feature list and only lowers the ones
/// explicitly set to 0: leaving `clig` out would switch contextual ligatures on
/// behind the switch's back.
#[must_use]
pub fn ligature_features(on: bool) -> gpui::FontFeatures {
    static LIGATURES_ON: std::sync::OnceLock<gpui::FontFeatures> = std::sync::OnceLock::new();
    static LIGATURES_OFF: std::sync::OnceLock<gpui::FontFeatures> = std::sync::OnceLock::new();
    let slot = if on { &LIGATURES_ON } else { &LIGATURES_OFF };
    slot.get_or_init(|| {
        let value = u32::from(on);
        gpui::FontFeatures(std::sync::Arc::new(vec![
            ("liga".to_owned(), value),
            ("clig".to_owned(), value),
            ("calt".to_owned(), value),
        ]))
    })
    .clone()
}

/// Checks whether a font family name is present in the platform's installed font list.
#[must_use]
pub fn font_family_available(name: &str, installed: &[String]) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && installed
            .iter()
            .any(|candidate| candidate.trim().eq_ignore_ascii_case(trimmed))
}

/// Resolves custom primary + CJK fallback font preferences against `installed`.
///
/// If `installed` is non-empty and a configured family is absent, the primary face
/// gracefully falls back to [`monospace_family`] and reports `primary_missing` /
/// `cjk_missing` so the Settings page can warn the user without breaking rendering.
#[must_use]
pub fn resolve_terminal_font(
    primary: Option<&str>,
    cjk: Option<&str>,
    ligatures: bool,
    installed: &[String],
) -> ResolvedTerminalFont {
    let default_mono = monospace_family();
    let validate = !installed.is_empty();
    let primary_trimmed = primary.map(str::trim).filter(|name| !name.is_empty());
    let cjk_trimmed = cjk.map(str::trim).filter(|name| !name.is_empty());

    let (effective_primary, primary_missing) = match primary_trimmed {
        Some(name) if !validate || font_family_available(name, installed) => {
            (name.to_owned(), false)
        }
        Some(_) => (default_mono.to_owned(), true),
        None => (default_mono.to_owned(), false),
    };

    let mut fallbacks = Vec::new();
    let mut cjk_missing = false;
    if let Some(cjk_name) = cjk_trimmed {
        if !validate || font_family_available(cjk_name, installed) {
            if !cjk_name.eq_ignore_ascii_case(&effective_primary) {
                fallbacks.push(cjk_name.to_owned());
            }
        } else {
            cjk_missing = true;
        }
    }
    if !effective_primary.eq_ignore_ascii_case(default_mono)
        && !fallbacks
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(default_mono))
    {
        fallbacks.push(default_mono.to_owned());
    }

    ResolvedTerminalFont {
        primary: effective_primary,
        fallbacks,
        primary_missing,
        cjk_missing,
        ligatures,
    }
}

/// Which terminal font slot a picker is choosing for (R12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalFontKind {
    /// Primary monospace / Nerd Font family.
    Primary,
    /// Optional CJK fallback font family.
    Cjk,
}

/// One selectable row in the terminal font picker dropdown (R12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontPickerOption {
    /// Follow the platform system default (clears the custom preference).
    SystemDefault,
    /// One installed font family discovered from the operating system.
    Installed(String),
    /// Manual custom font family name fallback when the query matches no installed font.
    Custom(String),
}

/// Filtered and smartly grouped installed-font candidates for the terminal font combobox (R12).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontPickerCatalog {
    /// Whether the leading "System default" option is included in the current list.
    pub include_system_default: bool,
    /// Prioritized installed fonts (recommended monospace/Nerd Fonts for Primary; CJK fonts for CJK).
    pub recommended: Vec<String>,
    /// Remaining installed fonts matching the search query.
    pub other: Vec<String>,
    /// Optional manual fallback entry when `query` is non-empty and not an exact installed font match.
    pub custom_entry: Option<String>,
}

impl FontPickerCatalog {
    /// Total number of selectable options across system default, installed groups, and custom fallback.
    #[must_use]
    pub fn total_selectable(&self) -> usize {
        usize::from(self.include_system_default)
            + self.recommended.len()
            + self.other.len()
            + usize::from(self.custom_entry.is_some())
    }

    /// Resolves a flat keyboard-navigation index to its corresponding [`FontPickerOption`].
    #[must_use]
    pub fn option_at(&self, index: usize) -> Option<FontPickerOption> {
        let mut cursor = index;
        if self.include_system_default {
            if cursor == 0 {
                return Some(FontPickerOption::SystemDefault);
            }
            cursor -= 1;
        }
        if cursor < self.recommended.len() {
            return Some(FontPickerOption::Installed(
                self.recommended[cursor].clone(),
            ));
        }
        cursor -= self.recommended.len();
        if cursor < self.other.len() {
            return Some(FontPickerOption::Installed(self.other[cursor].clone()));
        }
        cursor -= self.other.len();
        if cursor == 0 {
            return self.custom_entry.clone().map(FontPickerOption::Custom);
        }
        None
    }

    /// Maps a flat selectable `option_index` to its child index inside the scrollable
    /// font-picker list, accounting for non-selectable group header divs rendered before
    /// `recommended` and `other` (R12).
    #[must_use]
    pub fn scroll_child_index(&self, option_index: usize) -> usize {
        let mut opt_cursor = option_index;
        let mut child_cursor = 0usize;
        if self.include_system_default {
            if opt_cursor == 0 {
                return child_cursor;
            }
            opt_cursor -= 1;
            child_cursor += 1;
        }
        if !self.recommended.is_empty() {
            // Account for the "Recommended" section header child.
            child_cursor += 1;
            if opt_cursor < self.recommended.len() {
                return child_cursor + opt_cursor;
            }
            opt_cursor -= self.recommended.len();
            child_cursor += self.recommended.len();
        }
        if !self.other.is_empty() {
            // Account for the "Other installed fonts" section header child.
            child_cursor += 1;
            if opt_cursor < self.other.len() {
                return child_cursor + opt_cursor;
            }
            opt_cursor -= self.other.len();
            child_cursor += self.other.len();
        }
        child_cursor + opt_cursor
    }
}

/// Deduplicates (case-insensitively) and sorts installed system font family names (R12).
#[must_use]
pub fn normalize_installed_fonts(installed: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::<String>::new();
    let mut unique = Vec::with_capacity(installed.len());
    for raw in installed {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            unique.push(trimmed.to_owned());
        }
    }
    unique.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    unique
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InstalledFontsSnapshot {
    fonts: std::sync::Arc<Vec<String>>,
    rev: u64,
}

/// Process-wide cache for normalized OS font family names (R12).
///
/// Enumerating system fonts via DirectWrite/CoreText/Fontconfig is expensive on
/// every window or test bootstrap. Caching the normalized list process-wide keeps
/// repeated windows and terminal panes O(1) while exposing [`Self::refresh`] for
/// explicit user-triggered rescans when new fonts are installed.
struct InstalledFontsCache {
    state: std::sync::RwLock<Option<InstalledFontsSnapshot>>,
    next_rev: std::sync::atomic::AtomicU64,
    current_rev: std::sync::atomic::AtomicU64,
}

impl InstalledFontsCache {
    const fn new() -> Self {
        Self {
            state: std::sync::RwLock::new(None),
            next_rev: std::sync::atomic::AtomicU64::new(1),
            current_rev: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn current_rev(&self) -> u64 {
        self.current_rev.load(std::sync::atomic::Ordering::Acquire)
    }

    fn get_or_init(
        &self,
        enumerate: impl FnOnce() -> Vec<String>,
    ) -> (std::sync::Arc<Vec<String>>, u64) {
        if let Ok(guard) = self.state.read()
            && let Some(snapshot) = guard.as_ref()
        {
            return (std::sync::Arc::clone(&snapshot.fonts), snapshot.rev);
        }
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(snapshot) = guard.as_ref() {
            return (std::sync::Arc::clone(&snapshot.fonts), snapshot.rev);
        }
        let normalized = std::sync::Arc::new(normalize_installed_fonts(&enumerate()));
        let rev = self
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *guard = Some(InstalledFontsSnapshot {
            fonts: std::sync::Arc::clone(&normalized),
            rev,
        });
        self.current_rev
            .store(rev, std::sync::atomic::Ordering::Release);
        (normalized, rev)
    }

    fn refresh(
        &self,
        enumerate: impl FnOnce() -> Vec<String>,
    ) -> (std::sync::Arc<Vec<String>>, u64) {
        let normalized = std::sync::Arc::new(normalize_installed_fonts(&enumerate()));
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rev = self
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *guard = Some(InstalledFontsSnapshot {
            fonts: std::sync::Arc::clone(&normalized),
            rev,
        });
        self.current_rev
            .store(rev, std::sync::atomic::Ordering::Release);
        (normalized, rev)
    }
}

static GLOBAL_INSTALLED_FONTS: InstalledFontsCache = InstalledFontsCache::new();

/// O(1) atomic revision of the process-wide installed-fonts cache (`0` until initialized) (R12).
#[must_use]
pub fn installed_fonts_cache_rev() -> u64 {
    GLOBAL_INSTALLED_FONTS.current_rev()
}

/// Returns the process-wide cached normalized installed fonts, enumerating at most once
/// until [`refresh_installed_fonts`] is called (R12).
#[must_use]
pub fn cached_installed_fonts(
    enumerate: impl FnOnce() -> Vec<String>,
) -> (std::sync::Arc<Vec<String>>, u64) {
    GLOBAL_INSTALLED_FONTS.get_or_init(enumerate)
}

/// Explicitly re-enumerates OS fonts, updates the process-wide cache, and bumps its revision (R12).
#[must_use]
pub fn refresh_installed_fonts(
    enumerate: impl FnOnce() -> Vec<String>,
) -> (std::sync::Arc<Vec<String>>, u64) {
    GLOBAL_INSTALLED_FONTS.refresh(enumerate)
}

/// Returns the process-wide cached installed fonts for `window` without re-enumerating OS fonts (R12).
#[must_use]
pub fn cached_window_installed_fonts(window: &Window) -> (std::sync::Arc<Vec<String>>, u64) {
    cached_installed_fonts(|| window.text_system().all_font_names())
}

/// Explicitly rescans `window`'s text system for installed fonts and refreshes the global cache (R12).
#[must_use]
pub fn refresh_window_installed_fonts(window: &Window) -> (std::sync::Arc<Vec<String>>, u64) {
    refresh_installed_fonts(|| window.text_system().all_font_names())
}

/// Returns whether a font family name matches common monospace, coding, or Nerd Font families (R12).
#[must_use]
pub fn is_recommended_primary_font(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if TERMINAL_FONT_PRESETS
        .iter()
        .any(|preset| lower == preset.to_ascii_lowercase())
        || lower == monospace_family().to_ascii_lowercase()
    {
        return true;
    }
    const KEYWORDS: &[&str] = &[
        "mono",
        "nerd font",
        "nerd",
        "code",
        "consolas",
        "menlo",
        "monaco",
        "hack",
        "iosevka",
        "courier",
        "meslo",
        "cascadia",
        "caskaydia",
        "jetbrains",
        "fira",
        "maple",
        "sarasa",
        "inconsolata",
        "victor",
        "fantasque",
        "pragmata",
        "anonymous pro",
        "fixedsys",
        "terminal",
        "andale",
        "recursive",
        "lilex",
        "monaspace",
        "0xproto",
        "agave",
        "blex",
        "hasklig",
        "hermit",
        "hurmit",
        "intel one",
        "monoid",
        "mononoki",
        "operator",
        "profont",
        "proggy",
        "terminus",
    ];
    if KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }
    // Check standalone Nerd Font suffix/token (`NF`, `NFM`, `NFP`) without matching words like "Info".
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "nf" | "nfm" | "nfp"))
}

/// Returns whether a font family name matches common CJK (Chinese/Japanese/Korean) font families (R12).
#[must_use]
pub fn is_recommended_cjk_font(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "cjk",
        "source han",
        "hanwang",
        "hanzipen",
        "hanzi",
        "pingfang",
        "hiragino",
        "yahei",
        "simhei",
        "simsun",
        "nsimsun",
        "fangsong",
        "kaiti",
        "heiti",
        "songti",
        "yuanti",
        "sarasa",
        "lxgw",
        "wenquanyi",
        "wqy",
        "noto sans sc",
        "noto sans tc",
        "noto sans hk",
        "noto sans jp",
        "noto sans kr",
        "noto serif sc",
        "noto serif tc",
        "noto serif jp",
        "noto serif kr",
        "yu gothic",
        "yugothic",
        "yu mincho",
        "meiryo",
        "malgun",
        "gulim",
        "dotum",
        "batang",
        "ms gothic",
        "ms mincho",
        "ms pgothic",
        "ms pmincho",
        "jhenghei",
        "dengxian",
        "stheiti",
        "stsong",
        "stkaiti",
        "stfangsong",
        "apple sd gothic",
        "nanum",
        "pretendard",
        "spoqa",
        "harmonyos",
        "mi sans",
        "misans",
        "oppo sans",
        "alibaba",
        "smiley sans",
        "maple mono cn",
        "maple mono sc",
        "maple mono nf cn",
        "更纱",
        "思源",
        "微软雅黑",
        "黑体",
        "宋体",
        "楷体",
        "苹方",
        "霞鹜",
        "文泉驿",
        "仿宋",
        "冬青",
        "华文",
        "方正",
        "等线",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Filters and groups installed system fonts for the searchable terminal font combobox (R12).
///
/// - For [`TerminalFontKind::Primary`], prioritizes recommended / installed monospace and Nerd Fonts
///   (with built-in presets and the platform default first), followed by all other installed fonts.
/// - For [`TerminalFontKind::Cjk`], prioritizes installed CJK fonts, followed by all other installed fonts.
/// - Supports multi-token case-insensitive matching (e.g. `"jet mono"` or `"noto sc"`).
/// - When `query` is non-empty and does not match any installed font exactly (case-insensitively),
///   provides a `custom_entry` fallback so cross-device or not-yet-installed names remain usable.
#[must_use]
pub fn filter_font_candidates(
    installed: &[String],
    query: &str,
    kind: TerminalFontKind,
) -> FontPickerCatalog {
    let normalized = normalize_installed_fonts(installed);
    let trimmed_query = query.trim();
    let query_lower = trimmed_query.to_ascii_lowercase();
    let tokens: Vec<&str> = query_lower.split_whitespace().collect();

    let include_system_default = trimmed_query.is_empty()
        || (query_lower.len() >= 3
            && ("system default".starts_with(&query_lower)
                || "default".starts_with(&query_lower)
                || query_lower == "system"))
        || "跟随系统默认".contains(trimmed_query) && trimmed_query.chars().count() >= 2;

    let mut recommended = Vec::new();
    let mut other = Vec::new();
    let mut exact_match = false;

    for font in normalized {
        let lower = font.to_ascii_lowercase();
        if !trimmed_query.is_empty() && lower == query_lower {
            exact_match = true;
        }
        if !tokens.is_empty() && !tokens.iter().all(|tok| lower.contains(tok)) {
            continue;
        }
        let is_rec = match kind {
            TerminalFontKind::Primary => is_recommended_primary_font(&font),
            TerminalFontKind::Cjk => is_recommended_cjk_font(&font),
        };
        if is_rec {
            recommended.push(font);
        } else {
            other.push(font);
        }
    }

    if kind == TerminalFontKind::Primary {
        let default_mono = monospace_family();
        recommended.sort_by(|a, b| {
            let rank = |name: &str| -> usize {
                if let Some(pos) = TERMINAL_FONT_PRESETS
                    .iter()
                    .position(|preset| name.eq_ignore_ascii_case(preset))
                {
                    pos
                } else if name.eq_ignore_ascii_case(default_mono) {
                    TERMINAL_FONT_PRESETS.len()
                } else {
                    TERMINAL_FONT_PRESETS.len() + 1
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
                .then_with(|| a.cmp(b))
        });
    }

    let custom_entry =
        (!trimmed_query.is_empty() && !exact_match).then(|| trimmed_query.to_owned());

    FontPickerCatalog {
        include_system_default,
        recommended,
        other,
        custom_entry,
    }
}

/// What a close left behind, said where a person can still read it (R7, R21).
///
/// The closes whose result a person has to read share one shape: a serial driver
/// may still hold its port, a local shell's tree or threads may not have ended,
/// a connection worker may never have confirmed its goodbye. The pane keeps the
/// sentence on its own surface for as long as it is drawn, and the window shows
/// the same words when the pane is dropped in the same breath - a tab that
/// disappears with the reason inside it tells nobody anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseNotice {
    /// What the sentence is about: the serial device, the shell, the server.
    pub target: String,
    /// What remained.
    pub note: String,
}

/// What happened to the shell behind a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneState {
    /// The shell is running.
    Live,
    /// The shell could not be started.
    ///
    /// Kept apart from [Self::Lost] because the next step differs: a program that never
    /// ran needs its path or its permission fixed, while a session that was live and
    /// stopped can be reconnected as it is (R17).
    Failed(SessionFailure),
    /// The shell was live and stopped: a lost channel, a closed pipe, a dead peer.
    ///
    /// The reason still says what the layer reported; the variant says that the program
    /// did run, so nothing on screen may call this a launch failure.
    Lost(SessionFailure),
    /// The shell exited.
    Exited {
        /// How it ended.
        report: ExitReport,
    },
}

impl PaneState {
    /// Whether the pane still sends input to a process.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        matches!(self, Self::Live)
    }

    /// The failure to show, when the session ended badly.
    #[must_use]
    pub fn failure(&self) -> Option<SessionFailure> {
        match self {
            Self::Failed(failure) | Self::Lost(failure) => Some(failure.clone()),
            Self::Exited { report } => report.session_failure(),
            Self::Live => None,
        }
    }

    /// Short label for the pane bar, in the language the shell is using.
    #[must_use]
    pub fn label(&self, locale: Locale) -> String {
        let strings = locale.strings();
        match self {
            Self::Live => strings.terminal_live.to_owned(),
            Self::Failed(_) => strings.terminal_failed.to_owned(),
            Self::Lost(_) => strings.terminal_disconnected.to_owned(),
            Self::Exited { report } => match report {
                ExitReport::Clean => strings.terminal_exited.to_owned(),
                ExitReport::Code { code } => {
                    format!("{} ({code})", strings.terminal_exited)
                }
                ExitReport::Signal { signal } => {
                    format!("{} ({signal})", strings.terminal_terminated)
                }
            },
        }
    }
}

/// What feeds a pane.
///
/// The grid, the selection, the scrollback and the input encoding are the same for
/// both, which is the point of the shared terminal core: only the byte source
/// differs. A remote session is not a second terminal implementation.
pub enum PaneSource {
    /// A shell process on this machine.
    Local(LocalSession),
    /// A shell on a server, reached over SSH.
    Remote(RemoteSession),
    /// A shell on the target of a jump chain.
    Chain(ChainSession),
    /// An additional multiplexed PTY shell channel over a [`SharedSshTransport`] (R10).
    SharedShell(ShellSession),
    /// An open serial device (R21).
    ///
    /// A serial port is a byte stream in both directions and nothing more, so it is the
    /// same grid, selection, scrollback and copy a local shell uses: only the byte
    /// source differs. It is not a remote shell and it has no window size, which is why
    /// a resize is not sent anywhere.
    Serial(SerialLink),
    /// A Telnet session, directly or through SSH jump hosts (R6).
    ///
    /// The bytes it delivers are the remote end's terminal output with the protocol
    /// already taken out, so the grid, the log and the input encoding are the same a
    /// remote shell uses; a resize is reported to the device with NAWS.
    Telnet(crate::app::telnet::TelnetLink),
}

/// Something a source produced, in the terms the pane thinks in.
pub enum SourceEvent {
    /// Bytes a program wrote.
    Data(Vec<u8>),
    /// The program ended.
    Exited(ExitReport),
    /// The source stopped for a reason worth stating.
    Lost(String),
    /// What X11 forwarding of this session is doing (R11).
    ///
    /// Not output: it says whether a remote program can reach this machine's
    /// display, and is reported to the window the pane belongs to.
    X11(X11Status),
    /// What SSH agent forwarding of this session is doing (R1).
    AgentForward(AgentForwardStatus),
    /// Which operating system the server said it runs; the window keeps it for the
    /// host's tile.
    Platform(String),
}

/// Parse adjacent reads together; control events keep their position in the stream.
fn coalesce_output(events: Vec<SourceEvent>) -> Vec<SourceEvent> {
    let mut merged = Vec::new();
    for event in events {
        match event {
            SourceEvent::Data(bytes) => {
                if let Some(SourceEvent::Data(previous)) = merged.last_mut() {
                    previous.extend_from_slice(&bytes);
                } else {
                    merged.push(SourceEvent::Data(bytes));
                }
            }
            control => merged.push(control),
        }
    }
    merged
}

impl SourceEvent {
    /// The pane's view of an event a remote session reported.
    ///
    /// The window also uses this for a batch it drained before the pane existed —
    /// a connection notice and the first output often arrive together — so both
    /// paths agree on what output and an exit mean.
    pub(crate) fn from_remote(event: RemoteEvent) -> Option<Self> {
        match event {
            RemoteEvent::Data(bytes) => Some(Self::Data(bytes)),
            RemoteEvent::Exited { code } => Some(Self::Exited(match code {
                None | Some(0) => ExitReport::Clean,
                Some(code) => ExitReport::Code {
                    code: i32::try_from(code).unwrap_or(i32::MAX),
                },
            })),
            // A prompt or a connection notice belongs to the window, which owns the
            // attempt until the terminal exists; reaching a pane with one would mean
            // two owners, so it is ignored rather than drawn as output.
            RemoteEvent::HostKeyPrompt(_)
            | RemoteEvent::AuthChallenge(_)
            | RemoteEvent::Connected => None,
            RemoteEvent::X11(status) => Some(Self::X11(status)),
            RemoteEvent::AgentForward(status) => Some(Self::AgentForward(status)),
            RemoteEvent::Platform(platform) => Some(Self::Platform(platform)),
            RemoteEvent::Failed(error) => Some(Self::Lost(error.to_string())),
        }
    }
}

impl PaneSource {
    /// Whether the program at the other end runs on this computer, so a path or a
    /// shared-memory name it sends means something here (R10). Only a local shell
    /// does; an SSH shell, a Telnet device and a serial line are remote.
    fn runs_on_this_machine(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Remote(_)
            | Self::Chain(_)
            | Self::SharedShell(_)
            | Self::Serial(_)
            | Self::Telnet(_) => false,
        }
    }

    fn write(&mut self, bytes: &[u8], locale: Locale) -> Result<bool, String> {
        match self {
            Self::Local(session) => session.try_write(bytes).map_err(|error| error.to_string()),
            Self::Remote(session) => session.try_write(bytes),
            Self::Chain(session) => session.try_write(bytes),
            Self::SharedShell(session) => session.try_write(bytes),
            Self::Serial(link) => link.write_for(bytes, locale),
            Self::Telnet(link) => link.try_write(bytes),
        }
    }

    fn resize(&mut self, grid: GridSize) -> Result<(), String> {
        match self {
            Self::Local(session) => session.resize(grid),
            Self::Remote(session) => session.resize(pty_size(grid)),
            Self::Chain(session) => session.resize(pty_size(grid)),
            Self::SharedShell(session) => session.resize(pty_size(grid)),
            // A serial line has no window: the device sends and receives bytes and knows
            // nothing about rows or columns. Saying "resized" would be a claim about a
            // device that never heard of it, so nothing is sent and nothing is reported.
            Self::Serial(_) => Ok(()),
            Self::Telnet(link) => link.resize(pty_size(grid)),
        }
    }

    fn drain(&mut self, locale: Locale) -> Vec<SourceEvent> {
        match self {
            Self::Local(session) => session
                .drain()
                .into_iter()
                .map(|event| match event {
                    PtyEvent::Data(bytes) => SourceEvent::Data(bytes),
                    PtyEvent::Exited(report) => SourceEvent::Exited(report),
                    PtyEvent::ReadFailed(reason) => SourceEvent::Lost(reason),
                })
                .collect(),
            Self::Remote(session) => session
                .drain()
                .into_iter()
                .filter_map(SourceEvent::from_remote)
                .collect(),
            Self::SharedShell(session) => session
                .drain()
                .into_iter()
                .filter_map(SourceEvent::from_remote)
                .collect(),
            Self::Telnet(link) => link
                .drain()
                .into_iter()
                .map(|event| match event {
                    crate::app::telnet::LinkEvent::Data(bytes) => SourceEvent::Data(bytes),
                    crate::app::telnet::LinkEvent::Exited => SourceEvent::Exited(ExitReport::Clean),
                    crate::app::telnet::LinkEvent::Lost(reason) => SourceEvent::Lost(reason),
                })
                .collect(),
            Self::Serial(link) => link
                .poll_for(locale)
                .into_iter()
                .filter_map(|event| match event {
                    shellune_serial::SerialEvent::Received(bytes) => Some(SourceEvent::Data(bytes)),
                    // A device that went away is a session that was live and is not any
                    // more; the sentence the platform gave is kept.
                    shellune_serial::SerialEvent::Disconnected { error } => {
                        Some(SourceEvent::Lost(describe_for(&error, locale)))
                    }
                    // A release states no new state of the *terminal*: a close started
                    // here has already moved the pane, and a device that failed reported
                    // Disconnected first. The rest are facts about the line that
                    // `SerialLink` keeps for the bar - a refused send, a frame the driver
                    // cut short, bytes it dropped - and not changes of state.
                    shellune_serial::SerialEvent::Closed
                    | shellune_serial::SerialEvent::Sent { .. }
                    | shellune_serial::SerialEvent::SendIncomplete { .. }
                    | shellune_serial::SerialEvent::ReceiveOverflow { .. }
                    | shellune_serial::SerialEvent::BreakFailed { .. } => None,
                })
                .collect(),
            Self::Chain(session) => session
                .drain()
                .into_iter()
                .filter_map(|event| match event {
                    ChainEvent::Data(bytes) => Some(SourceEvent::Data(bytes)),
                    ChainEvent::Exited { code } => Some(SourceEvent::Exited(match code {
                        None | Some(0) => ExitReport::Clean,
                        Some(code) => ExitReport::Code {
                            code: i32::try_from(code).unwrap_or(i32::MAX),
                        },
                    })),
                    // The chain's own text names the hop. Mapping through
                    // session_failure would turn a disconnect into "the server".
                    ChainEvent::Failed(failure) => Some(SourceEvent::Lost(failure.to_string())),
                    ChainEvent::X11 { status, .. } => Some(SourceEvent::X11(status)),
                    ChainEvent::AgentForward { status, .. } => {
                        Some(SourceEvent::AgentForward(status))
                    }
                    ChainEvent::Platform(platform) => Some(SourceEvent::Platform(platform)),
                    ChainEvent::HopStarted(_)
                    | ChainEvent::HostKeyPrompt { .. }
                    | ChainEvent::ProxyConfirmation { .. }
                    | ChainEvent::AuthChallenge { .. }
                    | ChainEvent::HopReady(_)
                    | ChainEvent::Connected { .. } => None,
                })
                .collect(),
        }
    }

    /// Closes the source and returns what the close could not do (R7).
    ///
    /// The local session keeps such notes for what it owns: a shell outside its
    /// kill-on-close job, a process of its session that refused the signal, a
    /// thread that outlived its timeout. The remote transports keep theirs for
    /// the goodbye they could not confirm. The serial line reports its remainder
    /// through `CloseReport` instead.
    fn close(&mut self, locale: Locale) -> Vec<String> {
        match self {
            Self::Local(session) => {
                session.close();
                session.close_notes().to_vec()
            }
            Self::Remote(session) => {
                session.close();
                session.close_notes().to_vec()
            }
            Self::Chain(session) => {
                session.close();
                session.close_notes().to_vec()
            }
            Self::SharedShell(session) => {
                session.close();
                Vec::new()
            }
            Self::Telnet(link) => {
                link.close();
                Vec::new()
            }
            // A serial port is released through `SerialLink::close_for`, which reports
            // what the close achieved: the pane states a port it could not release
            // instead of pretending the device is free.
            Self::Serial(link) => {
                let _ = link.close_for(locale);
                Vec::new()
            }
        }
    }
}

/// The state a pane is left in when the user closes it (R7).
///
/// Clean only when the close really was: every note the close recorded is something
/// that did not end - a process tree the job never covered, a thread that outlived
/// its timeout - and a close with such a note must not read as a shell that simply
/// exited. The failure path is the one a lost session already uses, so the reason
/// is visible the same way whether the pane stays on screen or is read back later.
pub(crate) fn close_state(origin: &PaneOrigin, notes: &[String]) -> PaneState {
    if notes.is_empty() {
        PaneState::Exited {
            report: ExitReport::Clean,
        }
    } else {
        PaneState::Lost(origin.lost_failure(notes.join("; ")))
    }
}

fn pty_size(grid: GridSize) -> shellune_ssh::PtySize {
    shellune_ssh::PtySize::new(
        u32::try_from(grid.cols).unwrap_or(u32::MAX),
        u32::try_from(grid.rows).unwrap_or(u32::MAX),
    )
    .with_pixels(grid.pixel_width, grid.pixel_height)
}

/// What a pane is running, for labels and for the reason a failure names.
#[derive(Clone, Debug)]
pub enum PaneOrigin {
    /// A program on this machine.
    Local(LocalShell),
    /// A shell on a server.
    Remote {
        /// The address the session talks to, as the user sees it.
        target: String,
    },
    /// A serial device (R21).
    Serial {
        /// The port the session holds, as the platform spells it.
        device: String,
    },
    /// A Telnet endpoint (R6): a character session with no file channel to upload
    /// over and no clipboard of its own.
    Telnet {
        /// `host:port` of the endpoint.
        target: String,
    },
}

impl PaneOrigin {
    /// What the pane calls the thing it runs.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Local(shell) => shell.name(),
            Self::Remote { target } | Self::Telnet { target } => target,
            Self::Serial { device } => device,
        }
    }

    /// The failure a stopped source implies.
    ///
    /// A local program that started and then stopped needs different advice from an
    /// SSH session that lost its channel, which is why the origin decides.
    #[must_use]
    pub fn lost_failure(&self, reason: String) -> SessionFailure {
        match self {
            Self::Local(shell) => SessionFailure::LocalShellIoFailed {
                shell: shell.program().to_owned(),
                reason,
            },
            Self::Remote { target } | Self::Telnet { target } => SessionFailure::RemoteIoFailed {
                host: target.clone(),
                reason,
            },
            // The device is not a server and not a program: the sentence names the port
            // and keeps the platform reason, so a disconnected session says which device
            // went away and why instead of borrowing a network or a shell word (R21).
            Self::Serial { device } => SessionFailure::SerialDeviceFailed {
                port: device.clone(),
                reason,
            },
        }
    }
}

/// One terminal view backed by a local shell or a remote session.
/// What a pane asks of the window, for what it cannot do alone.
#[derive(Clone, Debug)]
pub enum PaneRequest {
    /// Files were dropped on a remote terminal: upload them, then type where
    /// they went.
    UploadFiles(Vec<std::path::PathBuf>),
    /// One or more files dropped on a local terminal could not be read due to
    /// OS / sandbox permissions (`PermissionDenied`).
    UnreadableDroppedPaths(Vec<std::path::PathBuf>),
    /// An image was pasted into a remote terminal: the server cannot read this
    /// computer's clipboard, so save it, upload it, then type where it went.
    PasteImage(gpui::Image),
    /// The server said which operating system it runs.
    Platform(String),
    /// Record an executed command into device-local cross-session history (R5).
    RecordCommandHistory {
        command: String,
        automated: bool,
        cwd: Option<String>,
        exit_code: Option<i32>,
        /// Names an automated command, so [`Self::FinishCommandHistory`] can say how
        /// this very submission ended.
        run: Option<u64>,
    },
    /// The shell reported how the automated command recorded as `run` ended.
    FinishCommandHistory { run: u64, exit_code: i32 },
    /// Highlight the selected text from now on: open the rule editor filled with it.
    HighlightSelection(String),
    /// Reuse the completed command in a local draft without sending input.
    EditCommand(String),
    /// Send the current terminal selection to the built-in AI assistant (R1, R6).
    SendSelectionToAi(String),
    /// Send one command block (command + retained output + exit status + cwd) to the
    /// built-in AI assistant and open it (R5).
    SendCommandBlockToAi {
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
    },
    /// Attach one failed command block and send the assistant the question of
    /// `intent` at once, from the failure hint or the block details (R2).
    /// Ask the model once, outside any conversation, for a command doing what
    /// `prompt` says (R3). The answer goes back through
    /// [`TerminalPane::inline_ai_finished`] under `id`; `cancel` is set when the card
    /// closes or asks again first.
    InlineAiGenerate {
        id: u64,
        prompt: String,
        include_recent_output: bool,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    /// Escalate an inline command prompt into the AI chat panel (with optional recent output).
    InlineAiEscalate {
        prompt: String,
        include_recent_output: bool,
    },
    /// Open the AI settings, where a provider is added (R3).
    OpenAiSettings,
    AskAiAboutBlock {
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
        intent: BlockAiIntent,
    },
    /// Save the current terminal selection as a new Runbook note draft.
    SaveSelectionToNote(String),
    /// Save one command block (command + output + exit status + cwd) as a new Runbook note draft.
    SaveCommandBlockToNote {
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
    },
    /// Split this terminal's pane along `axis`.
    Split(shellune_core::SplitAxis),
    /// Choose the host or shell of a split of this terminal's pane along `axis`.
    SplitWith(shellune_core::SplitAxis),
    /// The pane ended its log (writer failure or serial link release).
    LogEnded(LogReport),
    /// An OSC 8 link was not opened, and why (R1).
    LinkRefused(LinkRefusal),
    /// A file path on this computer was clicked with the link modifier (R6).
    OpenLocalPath(crate::app::path_open::PathOpen),
    /// A file path on the server was clicked with the link modifier: show it in the
    /// session's file view (R6).
    RevealRemotePath(String),
    /// The user changed the serial newline mode; persist it on the saved record.
    SerialFormatChanged(NewlineFormat),
    /// Reconnect this serial pane in-place, optionally switching to another detected port.
    SerialReconnect(Option<String>),
    /// Switch this serial pane's baud rate (release old handle first, then reopen in-place, R11).
    SerialSwitchBaud(u32),
    /// Enter was pressed in a terminal whose session is over: start it again when the
    /// banner above offers that, as other terminals do.
    Reconnect,
    /// The user gave this broadcasting pane input; the window sends the same input to
    /// the other panes of the group, each encoding it its own way (R1).
    Broadcast(BroadcastInput),
    /// The login script reached a step that sends a vault password: the window reads
    /// it now and hands it back with [`TerminalPane::deliver_login_secret`] (R3).
    LoginSecret {
        /// The step, counted from 0.
        step: usize,
        /// The shared vault credential the step names.
        credential: shellune_core::CredentialId,
    },
    /// These triggers fired, for the counts the trigger lists show (R3).
    TriggersFired(Vec<shellune_core::TriggerId>),
    /// A ZMODEM or trzsz transfer in this terminal needs the window: a file chooser,
    /// the transfer list, or a word to the user (R8).
    Inband(crate::app::inband::InbandRequest),
}

/// Whether a pane's shell was started with Shellune's shell integration (R1), for
/// the words the block panel shows while no command block has been reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntegrationStatus {
    /// Nothing is known: a pane that is not a shell Shellune started, or one whose
    /// integration is the user's own.
    #[default]
    Unknown,
    /// The integration was loaded (local) or will be typed at the first prompt (SSH).
    Loaded,
    /// The local switch in the terminal settings is off.
    LocalOff,
    /// The shell is not one the integration covers.
    Unsupported,
    /// The shell is covered, but its integration scripts could not be written, so
    /// it started without them.
    InstallFailed,
    /// The host's remote integration switch is off.
    RemoteOff,
    /// The host's switch is on, but the bootstrap line was not typed: the user typed
    /// first, or a full-screen program took over the first prompt.
    RemoteSkipped,
}

/// The SSH integration line's progress (R1, ADR-2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RemoteBootstrap {
    /// Nothing to type.
    #[default]
    Off,
    /// Waiting for the output to go quiet at a prompt.
    Armed,
    /// Typed, or given up on; never typed twice.
    Done,
}

/// How long the output has to stay quiet before the first prompt is assumed to be
/// waiting for input, so the SSH integration line can be typed (R1).
pub const REMOTE_BOOTSTRAP_QUIET: Duration = Duration::from_millis(400);

/// Whether `keystroke` is one that opens the menu of what has the keyboard: the
/// physical menu key, or Shift+F10.
pub(crate) fn is_menu_key(keystroke: &gpui::Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    (keystroke.key == "menu" && modifiers.number_of_modifiers() == 0)
        || (keystroke.key == "f10" && modifiers.shift && modifiers.number_of_modifiers() == 1)
}

/// Whether the text before the cursor reads like a shell prompt waiting for a
/// command, so the SSH integration line may be typed there (R1).
///
/// Only a line ending in a usual prompt character (`$`, `#`, `%`, `>`, `❯`, then
/// optional blanks) counts. A password, passphrase or confirmation prompt, a
/// "press a key" banner or a jump host menu never does, even when it ends in one
/// of those characters: typing the line there would hand it to that program, as a
/// failed password at worst.
#[must_use]
pub fn looks_like_shell_prompt(before_cursor: &str) -> bool {
    let trimmed = before_cursor.trim_end();
    let lower = trimmed.to_lowercase();
    const NOT_A_SHELL: [&str; 6] = [
        "password",
        "passphrase",
        "密码",
        "press",
        "continue",
        "opt>",
    ];
    if trimmed.ends_with(':') || NOT_A_SHELL.iter().any(|word| lower.contains(word)) {
        return false;
    }
    trimmed.ends_with(['$', '#', '%', '>', '\u{276f}'])
}

/// One piece of user input a broadcasting pane hands to the window (R1).
///
/// It is carried before it is encoded, never as bytes: a key, a commit and a paste turn
/// into different bytes in a pane whose program asked for application cursor keys or
/// bracketed paste, so every receiver encodes it with the modes its own program set.
#[derive(Clone, Debug, PartialEq)]
pub enum BroadcastInput {
    /// A key that is not plain text: Enter, the arrows, Ctrl combinations.
    Key(gpui::Keystroke),
    /// Text committed as typed, by the keyboard or an input method.
    Text(String),
    /// Text pasted (and, when it needed it, confirmed once for every member).
    Paste(String),
    /// A saved command, typed and submitted with one line break when `execute` says so.
    Command {
        /// The command, already without its trailing line breaks.
        text: String,
        /// Whether it runs, rather than only being typed.
        execute: bool,
    },
}

impl gpui::EventEmitter<PaneRequest> for TerminalPane {}

/// How long the cursor stays lit, and then dark, in one blink.
const CURSOR_BLINK: Duration = Duration::from_millis(530);

/// How long the cursor goes on blinking after the last input or output.
const CURSOR_REST: Duration = Duration::from_secs(15);

/// The focused cursor's blink.
///
/// A blinking cursor is how a terminal says "the keys land here" at a glance among
/// several panes and windows. It blinks only while the pane holds the keyboard, stays
/// lit while the user types or the program writes - a cursor that vanishes mid-word
/// is hard to follow - and does not blink at all under reduced motion.
///
/// Every half blink redraws the window, and drawing is what keeps the graphics driver's
/// memory in use. So the cursor also rests, lit and without a timer, while the window
/// is behind another one and after [`CURSOR_REST`] without input or output (R6).
#[derive(Default)]
struct CursorBlink {
    /// Whether the cursor is in the dark half of its blink.
    dark: bool,
    /// Whether the timer that drives the blink is running.
    running: bool,
    /// Whether the pane holds the keyboard of a window that is in front.
    live: bool,
    /// Until when the cursor stays lit after a key or new output.
    lit_until: Option<std::time::Instant>,
    /// When the pane last had input or output, or came back to the keyboard.
    used_at: Option<std::time::Instant>,
    /// Tells the blink when the keyboard comes to this pane and leaves it, and the
    /// window that was asked: a tab moved to another window asks that one.
    watch: Option<(gpui::WindowId, [gpui::Subscription; 2])>,
}

impl CursorBlink {
    /// Whether nothing has happened here for long enough to stop blinking.
    fn resting(&self, now: std::time::Instant) -> bool {
        self.used_at
            .is_none_or(|at| now.saturating_duration_since(at) >= CURSOR_REST)
    }
}

/// The background notices one terminal produced, without a trace of its text (R7).
///
/// Exactly two things are noticed: the program rang the bell, and a command block the
/// shell reported moved from running to ended. Neither carries a command line, output
/// or anything else the session printed, so a mark on a tab can never repeat what ran,
/// and a reminder that is switched off changes nothing about the bytes or the blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalAttention {
    /// The program rang the bell.
    pub bell: bool,
    /// A command ended, because the shell said so with an end marker.
    pub finished: bool,
}

impl TerminalAttention {
    /// Whether nothing is waiting to be collected.
    #[must_use]
    pub fn is_empty(self) -> bool {
        !self.bell && !self.finished
    }

    /// Adds another set of notices. Nothing is ever cleared by a merge.
    pub fn absorb(&mut self, other: Self) {
        self.bell |= other.bell;
        self.finished |= other.finished;
    }
}

/// A desktop notification a terminal asked the window to consider (R2).
///
/// Kept apart from [`TerminalAttention`], which never carries text: these do, and
/// only reach the desktop when the user has notifications on and the terminal is not
/// in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneNotice {
    /// A program asked with OSC 9 or OSC 777.
    Program(ProgramNotice),
    /// A command that ran for a while ended.
    Finished(FinishedCommand),
    /// A notifying trigger matched a line (R3).
    Trigger {
        /// The trigger's name.
        name: String,
        /// The line, with any secret the login script sent masked.
        line: String,
    },
}

/// A pane's login script and triggers, and what it still has to write for them (R3).
#[derive(Default)]
struct AutomationState {
    model: crate::app::automation::PaneAutomation,
    /// Answers the session's input budget has not taken yet, in order; a password is
    /// zeroed when its entry is dropped.
    outbox: std::collections::VecDeque<(shellune_core::SecretString, bool)>,
    retry: Option<gpui::Task<()>>,
    /// The timer of the step waiting now; replacing it cancels the previous one.
    timer: Option<gpui::Task<()>>,
}

/// What offering a saved command to a pane did (R6).
///
/// The window may only report what really happened: a body held behind the paste prompt
/// has not reached the shell, so it is not "inserted" or "sent" until the prompt is
/// answered, and cancelling it leaves nothing behind but the fact that nothing happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnippetOffer {
    /// The body is in this pane now, with or without its one line break; nothing waits.
    Written,
    /// The body waits behind the paste prompt. Nothing is written until it is confirmed,
    /// so this is not a completion.
    Waiting,
    /// The body held no command, so nothing was offered and nothing waits.
    Empty,
}

#[derive(Default)]
struct OutputRepaint {
    deadline: Option<std::time::Instant>,
    bytes: usize,
    pending: bool,
}

pub struct TerminalPane {
    /// Which session process this pane shows.
    ///
    /// Every event a source produces is checked against it before it is applied, and
    /// the window passes events with the tag it drained them under, so a batch that
    /// belongs to a process this pane does not show is dropped instead of being drawn
    /// into the wrong terminal.
    tag: EventTag,
    /// The session's own half of the bar under the grid, handed in by the window for
    /// the frame being drawn: where the session is and what can be done to it.
    session_slot: std::cell::RefCell<Option<SessionSlot>>,
    /// The banner the window puts above the grid for the next draw: why the session
    /// ended, or that it is coming back (ADR-6), and the first of its controls the
    /// keyboard reaches. Taken like the session's half of the bar.
    banner_slot: std::cell::RefCell<Option<(Vec<gpui::AnyElement>, Option<FocusHandle>)>>,
    /// The first control of the banner drawn last, which Tab reaches from a terminal
    /// that no longer takes input.
    banner_focus: std::cell::RefCell<Option<FocusHandle>>,
    /// A mark the window lays over the top of the grid for the next draw: in focus
    /// mode, where pane heads are hidden, the broadcast mark of a member (R1). Taken
    /// like the banner.
    corner_mark: std::cell::RefCell<Option<gpui::AnyElement>>,
    /// How wide the bar was at its last layout and how much of it the session's own
    /// middle group took: what decides which of its controls give way (R3).
    bar_room: std::cell::Cell<BarRoom>,
    /// Where the bar's "more" menu is open, when it is.
    more_menu: Option<gpui::Point<Pixels>>,
    /// Whether the bar carried the session's half at its last draw.
    bar_has_slot: std::cell::Cell<bool>,
    /// Whether the window is in focus mode, hiding the regular bottom bar.
    focus_mode: std::cell::Cell<bool>,
    /// The edge the find/block panel was last placed on. Keeping it between frames
    /// gives the pure overlay layout hysteresis instead of flickering on a boundary row.
    overlay_panel_side: std::cell::Cell<OverlayPanelSide>,
    core: TerminalCore,
    source: Option<PaneSource>,
    /// Protocol answers that the input budget has not accepted yet, whole and in order.
    ///
    /// They must stay ahead of later user input: a program uses the answer ordering to
    /// decide which query was answered, so a key may wait or be refused but may never
    /// overtake them.
    protocol_writes: std::collections::VecDeque<Vec<u8>>,
    protocol_retry: Option<gpui::Task<()>>,
    /// ZMODEM and trzsz transfers in this terminal's stream (R8): every chunk of output
    /// passes through it before the parser and the log see it.
    inband: crate::app::inband::InbandDriver,
    /// The clock of the running transfer, while one runs.
    inband_tick: Option<gpui::Task<()>>,
    #[cfg(test)]
    reject_writes: usize,
    /// What the pane is running: a program here, or a host over SSH.
    origin: PaneOrigin,
    /// The file this terminal's output is being written to, while it is (R3).
    log: Option<ActiveLog>,
    /// The login script, the triggers and the log mask of this session (R3).
    automation: AutomationState,
    /// Images converted for drawing, by the pixels they were made from, so pixels
    /// are converted once and not on every frame, and once however many times a
    /// program places them (R4, R10).
    image_cache: std::cell::RefCell<std::collections::HashMap<usize, CachedImage>>,
    /// How many images the last frame drew, for tests.
    #[cfg(test)]
    painted_images: std::cell::Cell<usize>,
    state: PaneState,
    /// Bytes written to the shell, kept so what the user typed can be inspected.
    ///
    /// Only a test reads this back: keeping every byte the user ever typed would
    /// grow for the life of the session, so a release build does not.
    #[cfg(test)]
    sent: Vec<u8>,
    font_size: f32,
    /// The size set in the settings: what "reset" in this pane goes back to. A step
    /// in the pane's own menu or by its keys changes only `font_size`.
    base_font_size: f32,
    cell: CellSize,
    grid: GridSize,
    viewport: Option<Bounds<Pixels>>,
    focus: FocusHandle,
    /// The left-button selection gesture, from the press to the release.
    drag: Option<SelectionDrag>,
    /// A timer is scrolling the view while a drag holds the pointer past the top
    /// or bottom edge of the grid.
    autoscrolling: bool,
    /// Whether the pointer is dragging the scrollback scrollbar track.
    scrollbar_drag: bool,
    /// Where the focused cursor is in its blink.
    cursor_blink: CursorBlink,
    /// Personalization & clipboard policy in force for this pane (R7).
    style_config: TerminalStyleConfig,
    /// Resolved GPUI primary font + fallback chain for grid measurement & drawing.
    resolved_font: ResolvedTerminalFont,
    /// Whether `resolved_font` has been checked against the window's installed fonts.
    font_validated: bool,
    /// Last process-wide installed-fonts cache revision validated by this pane (R12).
    font_cache_rev: u64,
    /// Monotonic revision bumped whenever `resolved_font` (faces or ligatures) changes (R13).
    font_revision: u64,
    /// Cached [`gpui::Font`] built from `resolved_font`, reused across frames in O(1) (R13).
    cached_gpui_font: std::cell::RefCell<Option<(u64, gpui::Font)>>,
    /// Cache key `(font_revision, font_size_bits, line_height_bits, scale_factor_bits)` for
    /// `self.cell`, avoiding redundant font resolution & glyph measurement on steady frames (R13).
    measured_cell_key: Option<(u64, u32, u32, u32)>,
    /// The button a program is being told is held, while it asked for the mouse.
    mouse_held: Option<TerminalMouseButton>,
    /// The cell the last motion report named, so moving inside one cell does not
    /// report it again.
    last_report_cell: Option<(usize, usize)>,
    /// Where the right-click menu is open.
    menu: Option<gpui::Point<Pixels>>,
    /// Openable `http(s)://` URL under the pointer when the right-click menu opened.
    menu_link: Option<String>,
    /// The keyboard cursor of the open menu, shared by the right-click menu and the
    /// "more" menu (ADR-5): the row's index in the menu's row list, `None` when the
    /// menu was opened with the pointer and no arrow key has been pressed yet.
    menu_cursor: Option<usize>,
    /// Scroll position of the right-click menu's card, so the cursor row can be
    /// scrolled into view in a menu taller than its cap.
    menu_scroll: gpui::ScrollHandle,
    /// The right-click menu's "Split" submenu: open or not, and where its keys are
    /// (ADR-6).
    menu_submenu: components::SubmenuState,
    /// Where the right-click menu's "Split" row was drawn, which its submenu opens
    /// beside.
    menu_split_row: std::rc::Rc<std::cell::Cell<gpui::Bounds<Pixels>>>,
    /// Scroll position of the "more" menu's card.
    more_scroll: gpui::ScrollHandle,
    /// Whether the command blocks panel holds the keyboard (ADR-6). Entered through
    /// the `terminal.focus_blocks` action; Escape hands the keyboard back to the grid.
    blocks_focused: bool,
    /// The section of the blocks panel the keyboard is on (ADR-6).
    blocks_part: BlocksPart,
    /// The filter the keyboard is on while [`BlocksPart::Filters`] is active.
    block_filter_cursor: usize,
    /// Whether the filters are folded into one drop-down, because the panel is too
    /// narrow to hold every filter on one line. Measured each frame the panel is drawn
    /// and read by the keyboard (R5).
    block_filters_folded: std::cell::Cell<bool>,
    /// Whether the folded filters' list is open.
    block_filter_menu_open: bool,
    /// Whether the open details' "More" menu - the copies and the note - is open (R5).
    block_more_open: bool,
    /// Which of the two panel menus above the frame being built drew. An open menu
    /// whose surface was not drawn - the panel hidden by the alternate screen, the
    /// filters back on one line of chips, the details gone - is closed after the
    /// frame, so it cannot spend the window's next Escape (R5).
    block_menus_drawn: std::cell::Cell<BlockMenusDrawn>,
    /// The selected row of the block list, an index into the cached id list.
    block_row: usize,
    /// The block whose details are open, when one is.
    block_details: Option<CommandBlockId>,
    /// The cached block id list; rebuilt only when its key changes (R5).
    listed_ids: Option<ListedIds>,
    /// Scroll position of the virtualized block rows.
    block_list_scroll: gpui::UniformListScrollHandle,
    /// Scroll position of the details area's retained output.
    block_output_scroll: gpui::ScrollHandle,
    /// Scroll state of the height-capped command-blocks panel.
    block_panel_scrolling: BlockPanelScrolling,
    /// Rows built since the counter was last read, for the virtualization test (R5).
    #[cfg(test)]
    block_rows_built: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// How often the id list was rebuilt, for the cache test (R5).
    #[cfg(test)]
    listed_ids_searches: std::cell::Cell<usize>,
    /// Commands fetched by rows built since the counter was last read (R5).
    #[cfg(test)]
    visible_row_commands: std::cell::Cell<usize>,
    /// Openable `http(s)://` URL currently hovered while the primary modifier is held.
    hovered_link: Option<DetectedLink>,
    /// The last local path checked for a hover, and whether it existed, so a still
    /// pointer does not ask the file system on every redraw (R6).
    path_exists_cache: Option<(std::path::PathBuf, bool)>,
    /// Whether this pane's shell was started with the shell integration (R1).
    integration: IntegrationStatus,
    /// The SSH integration line waiting for the first prompt (R1).
    remote_bootstrap: RemoteBootstrap,
    /// The quiet-period timer that types [`Self::remote_bootstrap`].
    remote_bootstrap_timer: Option<gpui::Task<()>>,
    /// Whether the modifier that opens the hovered link is held, so a click opens it.
    link_armed: bool,
    /// Last pointer position over the terminal viewport, for modifier-change updates.
    last_hover_position: Option<gpui::Point<Pixels>>,
    /// The modifiers held at the last pointer or modifier event, for re-checking the
    /// hovered link when the grid moves under a still pointer (R1).
    last_hover_modifiers: gpui::Modifiers,
    #[cfg(test)]
    opened_urls: Vec<String>,
    marked: Option<String>,
    last_copy: Option<String>,
    /// The selection a capture asked for, put back whenever the grid changes size.
    #[cfg(feature = "ui-capture")]
    capture_selection: Option<CaptureSelection>,
    /// Whether the hover was planted by a capture fixture rather than a pointer. The
    /// fixture has no OS pointer to move, so layout refreshes must not erase the link
    /// it is photographing; the hover is instead re-seated on the resized grid.
    #[cfg(feature = "ui-capture")]
    capture_link_hover: bool,
    locale: Locale,
    poll_task: Option<gpui::Task<()>>,
    /// A multi-line or high-risk paste that has not been confirmed.
    ///
    /// It is not encoded and not written until [`TerminalPane::confirm_paste`].
    /// Cancel drops it. Program keys are not answers to this prompt.
    pending_paste: Option<PendingPaste>,
    paste_waiting: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Active segmented line-by-line snippet sender (R6).
    line_sender: Option<LineSender>,
    next_line_sender_id: u64,
    /// Session-scoped custom highlight rules held in memory for this pane (R5).
    session_custom_rules: Vec<shellune_core::CustomHighlightRule>,
    /// Last command block recorded into local cross-session command history (R5).
    last_recorded_history_block: Option<CommandBlockId>,
    /// AI/MCP commands whose OSC 133 block has not finished: they are not recorded a
    /// second time as Manual, and a certain one gets its exit code (R2).
    reviewed_history: Vec<ReviewedHistory>,
    /// The number of the next automated command recorded in the history.
    next_history_run: u64,
    /// The selected text the open right-click menu offers to highlight.
    menu_highlight: Option<String>,
    /// Whether cross-session command history recording and menu entry are enabled on this pane.
    command_history_enabled: bool,
    /// Whether inline ghost command history suggestions are enabled on this pane.
    inline_history_suggestions_enabled: bool,
    /// Whether async local/SFTP path completion popups and ghost suffixes are enabled on this pane.
    path_completion_enabled: bool,
    /// Whether this SSH pane has SFTP available for async path completion (R5).
    sftp_path_completion_enabled: bool,
    /// Debounced async path completion state (R5).
    path_completion: PathCompletionState,
    /// Whether this pane belongs to its tab's broadcast group (R1).
    ///
    /// The window sets it; the pane only uses it to hand what the user typed, pasted
    /// or inserted here to the window, which sends it on to the other members. The
    /// pane never writes into another session itself.
    broadcasting: bool,
    ai_enabled: bool,
    /// Whether a failed command offers the assistant's explain/fix hint (R2).
    failure_hint_enabled: bool,
    /// The failed command the hint is about, until the next command starts, the
    /// hint is closed or Escape dismisses it (R2).
    failure_hint: Option<FailureHint>,
    /// The inline command generator's card, while it is open (R3).
    inline_ai: Option<inline_ai::InlineAi>,
    /// The identifier the next inline command request is sent under (R3).
    inline_ai_next: u64,
    /// The strip the last frame reserved under the grid for the failure hint, in
    /// logical pixels, or `None` when the grid kept its ordinary bottom margin. The
    /// measured viewport was laid out under this padding (R2).
    failure_hint_strip: Option<f32>,
    notes_enabled: bool,
    window_search: Option<window_search::WindowSearch>,
    search_open: bool,
    /// When set, typed text edits the search query instead of the shell.
    ///
    /// Ctrl+C, Ctrl+L and the program's own arrow keys were never taken by the
    /// search; Escape belongs to the find bar only while it holds the keyboard, and
    /// then it closes the bar and gives the terminal back (R1, R4).
    search_focused: bool,
    /// The part of the find bar Tab has put the keyboard on (ADR-6). The query is
    /// the part the bar opens on; the others are its controls, activated with
    /// Enter or Space.
    search_part: SearchPart,
    search_query: String,
    /// Standardized single-line text field backing the find bar (R4).
    search_field: gpui::Entity<crate::app::text_field::TextField>,
    /// True while the enclosing workbench draws the unified bottom status bar
    /// so this pane omits its own per-pane bar (R4).
    workbench_bar_managed: std::cell::Cell<bool>,
    /// Trailing right-side controls hidden by the workbench unified bottom bar.
    unified_bar_hidden: std::cell::Cell<usize>,
    /// True right after `open_search` seeds the query from terminal selection so typing
    /// replaces it and `search_selection_for_test` reports the full seeded span.
    search_seed_selected: bool,
    /// Byte offset of the editing caret inside [`Self::search_query`].
    search_cursor: usize,
    /// Active byte selection inside [`Self::search_query`] (e.g. `Ctrl/Cmd+A`).
    search_selection: Option<Range<usize>>,
    /// Whether new output arrived on the primary screen while parked in scrollback.
    unseen_output: bool,
    /// Why the query could not be compiled, in the expression engine's words.
    ///
    /// An unusable expression is its own answer: it is never drawn as "no matches".
    search_error: Option<String>,
    input_busy: bool,
    output_repaint: OutputRepaint,
    output_search_at: Option<std::time::Instant>,
    /// Output reached the grid while the bar was open and has not been counted yet.
    ///
    /// Every output path only sets this; the count follows at most once per
    /// [`OUTPUT_SEARCH_INTERVAL`], and the bar says "updating" until it does, so a
    /// stale count is never shown as the current one (R1, R5).
    output_search_pending: bool,
    /// The deferred recount for output that arrived outside the poll loop, which
    /// waits on the source's own wakeup and would otherwise leave it pending.
    search_flush: Option<gpui::Task<()>>,
    /// The match the reader was on was dropped by the scrollback limit during a
    /// recount. Cleared when the reader moves on or changes the query.
    search_evicted: bool,
    search_hits: Vec<HistoryPosition>,
    /// Index of the match the viewport was last put on, counted from zero.
    search_at: usize,
    /// The current hit follows its text through scrolling and line wrapping.
    search_mark: Option<SearchMark>,
    /// Literal, case and expression switches, shared by the scrollback and the blocks.
    search_options: SearchOptions,
    /// Top row of the viewport when the bar opened, put back when it closes.
    ///
    /// `None` means the viewport was pinned to the live bottom. A display offset
    /// is not stored: while the reader is parked in history, new output increases
    /// that offset so the same rows stay on screen, and the old number would
    /// close onto a lower row.
    search_scroll: Option<LineAnchor>,
    /// Lines a trackpad has scrolled that did not add up to a whole line yet.
    ///
    /// A trackpad reports most of a gesture in deltas smaller than one line.
    /// Moving a line for each of them turns a gentle flick into a jump, and makes
    /// a stray sub-pixel event — the ones a gesture ends with as the fingers
    /// settle — a whole line of its own, which reads as the view scrolling by
    /// itself. The fraction waits until it adds up.
    scroll_fraction: f32,
    /// Horizontal columns a trackpad has scrolled that did not add up to a whole
    /// step yet, for mouse-reporting programs (66/67).
    scroll_fraction_x: f32,
    /// A phased trackpad gesture stays at the bottom once it reaches it. Its
    /// settling/momentum events can reverse direction; only a new gesture may
    /// leave the bottom again. Unphased mouse wheels do not use this latch.
    scroll_gesture_active: bool,
    scroll_gesture_pinned: bool,
    /// Monotonic command-block and output progress channel for async completion watchers (R7).
    progress: ProgressTracker,
    block_filter: BlockFilter,
    /// The shortcuts the pane's own controls answer, as the bindings in force show
    /// them (R5). The view keeps this in step with the settings page.
    shortcuts: TerminalShortcuts,
    /// Background notices the window has not collected yet (R7).
    ///
    /// They are taken by the window, which knows which tab is on screen; this pane only
    /// remembers that something happened, never what it was.
    attention: TerminalAttention,
    /// Desktop notifications waiting for the window to decide about them (R2).
    system_notices: Vec<PaneNotice>,
    /// What X11 forwarding of this session reported last (R11).
    ///
    /// Taken by the window like the background notices are: the pane only holds
    /// what arrived since the last look.
    x11: Option<X11Status>,
    /// What SSH agent forwarding of this session reported last (R1).
    agent_forward: Option<AgentForwardStatus>,
    /// The working directory the shell last stated with OSC 7 (R15).
    ///
    /// Taken by the window like the notices are: the pane reports that the shell
    /// said where it is, and the window - which knows whether a file view is open
    /// for this session - decides whether a directory follows. A pane whose shell
    /// has said nothing keeps `None`, which is why nothing is ever assumed.
    directory: Option<String>,
    /// The title the program running here last gave its window (OSC 0/2), already
    /// cleaned by [`program_title_in_limits`]; `None` when it set none or took it
    /// back. It is the program's own text and never trusted: the window shows it on
    /// the tab beside the session's own name and keeps it out of everything else.
    program_title: Option<String>,
    /// Whether [`Self::program_title`] changed since the window last looked.
    title_changed: bool,
    /// What the shell could not be given when it started (R14, R15).
    ///
    /// Read once from the session and kept, because the notice belongs to this pane
    /// for as long as it is on screen: the environment of a running shell cannot
    /// change, and a note that disappeared would leave the user with an unexplained
    /// locale or an unexplained missing program.
    environment_notes: Vec<ShellEnvironmentNote>,
    /// What a serial pane remembers beside its session (R21).
    ///
    /// Kept in the pane rather than in [`SerialLink`] because it outlives the port: the
    /// device, its settings, the two send habits, the port list and the one line about
    /// the line are what a pane whose device could not be opened still has to show.
    serial: Option<SerialPane>,
}

/// Snapshot of terminal output and command-block progress for async completion watchers (R7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalProgress {
    /// Monotonic counter from [`TerminalCore::block_generation`], bumped whenever a
    /// command block starts, updates, or finishes.
    pub block_generation: u64,
    /// Total count of OSC 133/633 commands completed on this pane.
    pub completed_blocks: u64,
    /// Monotonic counter bumped whenever output bytes are processed by the terminal.
    pub output_generation: u64,
}

#[derive(Debug)]
pub enum ReviewedInputError {
    Draft,
    Refused,
}

/// Quote state tracked by [`ShellInputLine`] without storing typed characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ShellQuoteState {
    #[default]
    None,
    Single,
    Double,
    Backtick,
}

/// For shells without prompt markers, complete single-line commands can release
/// the next automatic Enter. Editing keys, unclosed quotes/grouping, trailing
/// continuation operators, heredocs, and compound statements require a fresh
/// OSC input marker or an explicit user interrupt.
/// The prefix refers only to static keywords, never a buffer of typed bytes.
struct ShellInputLine {
    keyword_prefix: Option<&'static str>,
    at_command_pos: bool,
    quote: ShellQuoteState,
    escape_next: bool,
    in_comment: bool,
    paren_depth: u16,
    brace_depth: u16,
    if_depth: u16,
    loop_depth: u16,
    case_depth: u16,
    trailing_continuation: bool,
    pending_amp: bool,
    pending_lt: bool,
    just_saw_double_lt: bool,
    has_heredoc: bool,
    saw_token_char: bool,
    requires_prompt: bool,
}

impl Default for ShellInputLine {
    fn default() -> Self {
        Self {
            keyword_prefix: Some(""),
            at_command_pos: true,
            quote: ShellQuoteState::None,
            escape_next: false,
            in_comment: false,
            paren_depth: 0,
            brace_depth: 0,
            if_depth: 0,
            loop_depth: 0,
            case_depth: 0,
            trailing_continuation: false,
            pending_amp: false,
            pending_lt: false,
            just_saw_double_lt: false,
            has_heredoc: false,
            saw_token_char: false,
            requires_prompt: false,
        }
    }
}

impl ShellInputLine {
    const KEYWORDS: &'static [&'static str] = &[
        "if", "then", "else", "elif", "fi", "for", "foreach", "select", "do", "done", "case",
        "esac", "while", "until", "function", "coproc", "repeat", "switch", "begin", "try", "time",
    ];

    fn flush_command_word(&mut self) {
        if self.at_command_pos {
            if let Some(word) = self.keyword_prefix
                && !word.is_empty()
                && Self::KEYWORDS.contains(&word)
            {
                match word {
                    "time" => {
                        // Single-line pipeline timing prefix; next word is still command position.
                        self.start_command_position();
                        return;
                    }
                    "if" => {
                        self.if_depth = self.if_depth.saturating_add(1);
                        self.start_command_position();
                        return;
                    }
                    "then" | "else" | "elif" => {
                        if self.if_depth == 0 {
                            self.requires_prompt = true;
                        } else {
                            self.start_command_position();
                            return;
                        }
                    }
                    "fi" => {
                        if self.if_depth == 0 {
                            self.requires_prompt = true;
                        } else {
                            self.if_depth -= 1;
                        }
                    }
                    "for" | "select" | "while" | "until" => {
                        self.loop_depth = self.loop_depth.saturating_add(1);
                    }
                    "do" => {
                        if self.loop_depth == 0 {
                            self.requires_prompt = true;
                        } else {
                            self.start_command_position();
                            return;
                        }
                    }
                    "done" => {
                        if self.loop_depth == 0 {
                            self.requires_prompt = true;
                        } else {
                            self.loop_depth -= 1;
                        }
                    }
                    "case" => {
                        self.case_depth = self.case_depth.saturating_add(1);
                    }
                    "esac" => {
                        if self.case_depth == 0 {
                            self.requires_prompt = true;
                        } else {
                            self.case_depth -= 1;
                        }
                    }
                    _ => {
                        self.requires_prompt = true;
                    }
                }
            }
            if self.saw_token_char {
                self.at_command_pos = false;
                self.keyword_prefix = None;
            }
        }
    }

    fn start_command_position(&mut self) {
        self.at_command_pos = true;
        self.keyword_prefix = Some("");
        self.saw_token_char = false;
    }

    fn has_open_structure(&self) -> bool {
        self.escape_next
            || self.quote != ShellQuoteState::None
            || self.paren_depth > 0
            || self.brace_depth > 0
            || self.if_depth > 0
            || self.loop_depth > 0
            || self.case_depth > 0
            || self.trailing_continuation
            || self.has_heredoc
    }

    fn observe(&mut self, bytes: &[u8]) {
        if bytes == b"\x03" {
            *self = Self::default();
            return;
        }
        // Bracketed paste wrappers are added locally. Inspect only the input
        // between them, preserving any embedded controls as ambiguous input.
        let (body, submit) = if let Some(wrapped) = bytes.strip_prefix(b"\x1b[200~") {
            if let Some(body) = wrapped.strip_suffix(b"\x1b[201~\r") {
                (body, Some(b'\r'))
            } else {
                (wrapped.strip_suffix(b"\x1b[201~").unwrap_or(bytes), None)
            }
        } else {
            (bytes, None)
        };
        let total_len = body.len() + usize::from(submit.is_some());
        for (idx, byte) in body.iter().copied().chain(submit).enumerate() {
            let is_last = idx + 1 == total_len;
            if self.requires_prompt {
                return;
            }
            // Control / editing / escape bytes (except TAB, CR, LF) make the
            // edited command line ambiguous without an OSC prompt marker.
            if (byte < 0x20 && !matches!(byte, b'\t' | b'\r' | b'\n')) || byte == 0x7f {
                self.requires_prompt = true;
                return;
            }

            if matches!(byte, b'\r' | b'\n') {
                self.flush_command_word();
                self.in_comment = false;
                if self.escape_next && !is_last {
                    // Line-continuation backslash followed by another line in the same submission.
                    self.escape_next = false;
                    continue;
                }
                if !is_last && self.has_open_structure() {
                    // Inside a multi-line submitted block (e.g. `if ...\nthen\n...\nfi\r`),
                    // keep parsing subsequent lines of this submission before judging completion.
                    if self.quote == ShellQuoteState::None {
                        self.start_command_position();
                    }
                    continue;
                }
                if is_last && self.has_heredoc && heredocs_closed_in_submission(body) {
                    self.has_heredoc = false;
                }
                if self.requires_prompt || self.has_open_structure() {
                    self.requires_prompt = true;
                } else {
                    *self = Self::default();
                }
                continue;
            }

            if self.in_comment {
                continue;
            }

            // Inside single quotes, everything is literal until the closing `'`.
            if self.quote == ShellQuoteState::Single {
                if byte == b'\'' {
                    self.quote = ShellQuoteState::None;
                }
                continue;
            }

            // Inside double quotes, backslash escapes the next character.
            if self.quote == ShellQuoteState::Double {
                if self.escape_next {
                    self.escape_next = false;
                } else if byte == b'\\' {
                    self.escape_next = true;
                } else if byte == b'"' {
                    self.quote = ShellQuoteState::None;
                }
                continue;
            }

            // Inside backticks, backslash escapes the next character.
            if self.quote == ShellQuoteState::Backtick {
                if self.escape_next {
                    self.escape_next = false;
                } else if byte == b'\\' {
                    self.escape_next = true;
                } else if byte == b'`' {
                    self.quote = ShellQuoteState::None;
                }
                continue;
            }

            // Outside quotes: handle an active backslash escape first.
            if self.escape_next {
                self.escape_next = false;
                self.pending_amp = false;
                self.pending_lt = false;
                self.just_saw_double_lt = false;
                self.trailing_continuation = false;
                self.saw_token_char = true;
                self.keyword_prefix = None;
                continue;
            }

            // Detect `<<` heredoc vs `<<<` here-string: a second `<` marks a
            // heredoc; a third `<` immediately after turns it into a single-line
            // here-string unless another heredoc already appeared earlier.
            if self.just_saw_double_lt {
                self.just_saw_double_lt = false;
                if byte == b'<' {
                    self.has_heredoc = false;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                    continue;
                }
            }
            if self.pending_lt {
                self.pending_lt = false;
                if byte == b'<' {
                    let had_prior_heredoc = self.has_heredoc;
                    self.has_heredoc = true;
                    self.just_saw_double_lt = !had_prior_heredoc;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                    continue;
                }
            }

            if self.pending_amp {
                self.pending_amp = false;
                if byte == b'&' {
                    // `&&` is a trailing continuation operator until another token appears.
                    self.trailing_continuation = true;
                    self.start_command_position();
                    continue;
                }
                // Single `&` starts a new command position without forcing continuation.
                self.start_command_position();
            }

            match byte {
                b' ' | b'\t' => {
                    self.flush_command_word();
                }
                b'#' if !self.saw_token_char => {
                    self.in_comment = true;
                }
                b'\\' => {
                    self.escape_next = true;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'\'' => {
                    self.quote = ShellQuoteState::Single;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'"' => {
                    self.quote = ShellQuoteState::Double;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'`' => {
                    self.quote = ShellQuoteState::Backtick;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'|' => {
                    self.flush_command_word();
                    self.trailing_continuation = true;
                    self.start_command_position();
                }
                b'&' => {
                    self.flush_command_word();
                    self.pending_amp = true;
                }
                b';' => {
                    self.flush_command_word();
                    self.trailing_continuation = false;
                    self.start_command_position();
                }
                b'(' => {
                    self.flush_command_word();
                    self.paren_depth = self.paren_depth.saturating_add(1);
                    self.trailing_continuation = false;
                    self.start_command_position();
                }
                b')' => {
                    self.flush_command_word();
                    if self.paren_depth == 0 {
                        if self.case_depth > 0 {
                            self.trailing_continuation = false;
                            self.start_command_position();
                            continue;
                        }
                        self.requires_prompt = true;
                        return;
                    }
                    self.paren_depth -= 1;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'{' => {
                    self.brace_depth = self.brace_depth.saturating_add(1);
                    self.trailing_continuation = false;
                    if self.at_command_pos && !self.saw_token_char {
                        self.start_command_position();
                    } else {
                        self.saw_token_char = true;
                        self.keyword_prefix = None;
                    }
                }
                b'}' => {
                    self.flush_command_word();
                    if self.brace_depth == 0 {
                        self.requires_prompt = true;
                        return;
                    }
                    self.brace_depth -= 1;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                b'<' => {
                    self.pending_lt = true;
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    self.keyword_prefix = None;
                }
                _ => {
                    self.trailing_continuation = false;
                    self.saw_token_char = true;
                    if self.at_command_pos
                        && let Some(prefix) = self.keyword_prefix
                    {
                        if byte.is_ascii_alphabetic() {
                            self.keyword_prefix = Self::KEYWORDS.iter().find_map(|word| {
                                (word.starts_with(prefix)
                                    && word.as_bytes().get(prefix.len())
                                        == Some(&byte.to_ascii_lowercase()))
                                .then(|| &word[..prefix.len() + 1])
                            });
                        } else {
                            self.keyword_prefix = None;
                        }
                    }
                }
            }
        }
    }
}

/// Returns `true` when every `<<DELIM` / `<<-DELIM` / `<<'DELIM'` heredoc opened
/// inside a single submitted multi-line command buffer is closed by a matching
/// terminator line later in the same buffer.
fn heredocs_closed_in_submission(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let lines: Vec<&str> = text.split(['\n', '\r']).collect();
    if lines.len() < 2 {
        return false;
    }
    let mut pending: Vec<(String, bool)> = Vec::new();
    let mut saw_any = false;
    let mut line_idx = 0usize;
    while line_idx < lines.len() {
        let line = lines[line_idx];
        line_idx += 1;
        if let Some((delim, strip_tabs)) = pending.first() {
            let candidate = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if candidate == delim {
                pending.remove(0);
            }
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            if bytes[i] == b'<' && bytes[i + 1] == b'<' {
                if bytes.get(i + 2) == Some(&b'<') {
                    // `<<<` here-string, not a heredoc.
                    i += 3;
                    continue;
                }
                i += 2;
                let strip_tabs = if bytes.get(i) == Some(&b'-') {
                    i += 1;
                    true
                } else {
                    false
                };
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                let mut delim = String::new();
                while i < bytes.len()
                    && !matches!(bytes[i], b' ' | b'\t' | b';' | b'|' | b'&' | b'>' | b'<')
                {
                    let b = bytes[i];
                    if matches!(b, b'\'' | b'"' | b'\\') {
                        i += 1;
                        continue;
                    }
                    delim.push(b as char);
                    i += 1;
                }
                if delim.is_empty() {
                    return false;
                }
                saw_any = true;
                pending.push((delim, strip_tabs));
            } else {
                i += 1;
            }
        }
    }
    saw_any && pending.is_empty()
}

/// Only metadata is retained, never keystrokes or credentials.
#[derive(Default)]
struct TerminalInputState {
    revision: u64,
    last_unreviewed: u64,
    line: ShellInputLine,
    draft: bool,
    reserved: Option<CommandBlockId>,
    uncertain: bool,
}

struct ProgressTracker {
    input: TerminalInputState,
    tx: tokio::sync::watch::Sender<TerminalProgress>,
    last_output_at: Option<std::time::Instant>,
}

impl Default for ProgressTracker {
    fn default() -> Self {
        let (tx, _rx) = tokio::sync::watch::channel(TerminalProgress::default());
        Self {
            tx,
            input: TerminalInputState::default(),
            last_output_at: None,
        }
    }
}

impl ProgressTracker {
    fn note_activity(&mut self, block_generation: u64, commands_finished: usize) {
        self.last_output_at = Some(std::time::Instant::now());
        self.tx.send_modify(|progress| {
            progress.block_generation = block_generation;
            progress.completed_blocks = progress
                .completed_blocks
                .saturating_add(commands_finished as u64);
            progress.output_generation = progress.output_generation.saturating_add(1);
        });
    }
}

/// What a terminal's copy, paste and search controls answer, written the way a
/// person reads a shortcut. `None` means the action is unbound, so the tooltip and the
/// menu say nothing rather than naming a key the window would not take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalShortcuts {
    /// The search action, `Ctrl+Shift+F` or `⌘F` by default.
    pub search: Option<String>,
    /// The copy action, `Ctrl+C` or `⌘C` by default. With nothing selected the
    /// combination stays the program's own key (an interrupt on Ctrl+C).
    pub copy: Option<String>,
    /// The paste action, `Ctrl+V` or `⌘V` by default.
    pub paste: Option<String>,
    /// Split pane right.
    pub split_right: Option<String>,
    /// Split pane down.
    pub split_down: Option<String>,
    /// Jump back to the live output, `Ctrl+Shift+End` or `⌘↓` by default.
    pub jump_bottom: Option<String>,
    /// Open cross-session command history search, `Ctrl+Shift+H` or `⇧⌘H` by default.
    pub command_history: Option<String>,
    /// The terminal font steps and reset, `Ctrl++`, `Ctrl+-` and `Ctrl+0` by default.
    pub font_increase: Option<String>,
    pub font_decrease: Option<String>,
    pub font_reset: Option<String>,
}

impl TerminalShortcuts {
    /// The labels of the bindings in force.
    #[must_use]
    pub fn of(keymap: &crate::app::keymap::Keymap) -> Self {
        Self {
            search: keymap.label("terminal.search"),
            copy: keymap.label("terminal.copy"),
            paste: keymap.label("terminal.paste"),
            split_right: keymap.label("pane.split-right"),
            split_down: keymap.label("pane.split-down"),
            jump_bottom: keymap.label("terminal.jump_bottom"),
            command_history: keymap.label("history.open"),
            font_increase: keymap.label("terminal.font_increase"),
            font_decrease: keymap.label("terminal.font_decrease"),
            font_reset: keymap.label("terminal.font_reset"),
        }
    }

    /// The default catalogue labels, which a pane starts with before the view hands
    /// it the bindings really in force.
    #[must_use]
    pub fn defaults() -> Self {
        Self::of(&crate::app::keymap::Keymap::defaults(
            crate::app::nav::Platform::current(),
        ))
    }
}

/// Text made into a find-bar query: line breaks have no meaning in a query, so each
/// line is kept and they are joined by a space.
///
/// A paste into the bar and a selection that opens it go through this one rule, so the
/// same text always becomes the same query (R1).
fn utf16_to_utf8_offset(text: &str, utf16: usize) -> usize {
    let mut seen = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if seen >= utf16 {
            return byte_idx;
        }
        seen += ch.len_utf16();
    }
    text.len()
}

fn utf8_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    text[..byte_offset.min(text.len())].encode_utf16().count()
}

fn single_line_query(text: &str) -> String {
    text.lines().collect::<Vec<_>>().join(" ")
}

/// Decodes a `file://` URL or single-line local absolute path, if `text` looks like one.
fn parse_single_local_file_path(text: &str) -> Option<std::path::PathBuf> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains(['\r', '\n']) {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("file://localhost/")
        .map(|p| format!("/{p}"))
        .or_else(|| trimmed.strip_prefix("file:///").map(|p| format!("/{p}")))
    {
        let decoded = decode_percent_utf8(&rest);
        return Some(std::path::PathBuf::from(decoded));
    }
    let path = std::path::Path::new(trimmed);
    if path.is_absolute() || trimmed.starts_with('/') {
        Some(path.to_path_buf())
    } else {
        None
    }
}

fn decode_percent_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Whether `path` fails an open/read check specifically with `PermissionDenied`.
pub(crate) fn path_is_permission_denied(path: &std::path::Path) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::read_dir(path)
            .err()
            .is_some_and(|err| err.kind() == std::io::ErrorKind::PermissionDenied),
        Ok(_) => std::fs::File::open(path)
            .err()
            .is_some_and(|err| err.kind() == std::io::ErrorKind::PermissionDenied),
        Err(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

/// Whether clipboard `text` is a single unreadable local file path (for instance a
/// macOS sandboxed `Library/Containers/...` file URL placed alongside raw image bytes
/// by apps such as Telegram).
pub(crate) fn clipboard_text_is_unreadable_sandbox_path(text: &str) -> bool {
    let Some(path) = parse_single_local_file_path(text) else {
        return false;
    };
    if path_is_permission_denied(&path) {
        return true;
    }
    let normalized = path.to_string_lossy();
    let in_macos_container = normalized.contains("/Library/Containers/")
        || normalized.contains("/Library/Group Containers/");
    in_macos_container && std::fs::File::open(&path).is_err()
}

/// One command the assistant or MCP submitted, until the shell reports its end (R2).
#[derive(Clone, Debug)]
struct ReviewedHistory {
    command: String,
    /// The blocks the submission can be; the last one is its own when `certain`.
    blocks: std::ops::RangeInclusive<u64>,
    certain: bool,
    /// The recorded entry waiting for its result, when there is one.
    run: Option<u64>,
}

impl ReviewedHistory {
    /// Whether the finished block `id`, which ran `command`, is this submission's.
    fn owns(&self, id: CommandBlockId, command: &str) -> bool {
        if self.certain {
            return id.get() == *self.blocks.end();
        }
        self.blocks.contains(&id.get())
            && (self.command == command || self.command.lines().any(|line| line.trim() == command))
    }
}

/// The selected text a highlight rule can be made of: one line that is not blank and
/// not longer than a rule's pattern may be (R3).
fn highlightable_selection(text: &str) -> Option<String> {
    let text = text.trim();
    shellune_core::check_rule_pattern(text)
        .is_ok()
        .then(|| text.to_owned())
}

/// The ink a highlight rule's matches are drawn in on the terminal's own background,
/// and that background, so a rule shows the colour the output will have (R3).
pub(crate) fn highlight_sample_colors(
    slot: shellune_core::HighlightColorSlot,
) -> (gpui::Rgba, gpui::Rgba) {
    let canvas = color_of(palette::BACKGROUND);
    let foreground = color_of(shellune_terminal::custom_highlight_colour(slot));
    (ink(foreground, canvas, false), canvas)
}

/// Conservative filter excluding obvious password/token-bearing commands from
/// device-local cross-session command history (R5).
pub(crate) fn looks_like_secret_command(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    const FORBIDDEN_PATTERNS: &[&str] = &[
        "password=",
        "passwd=",
        "mysql_pwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "access_token=",
        "auth_token=",
        "bearer ",
        "--password",
        "--passwd",
        "--secret",
        "--token",
        "sshpass ",
        "chpasswd",
    ];
    FORBIDDEN_PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn resolve_completion_dir(cwd: &str, dir_prefix: &str, is_local: bool) -> String {
    if dir_prefix.is_empty() {
        return cwd.to_owned();
    }
    if dir_prefix.starts_with('/') {
        return dir_prefix.to_owned();
    }
    if let Some(rest) = dir_prefix.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
    {
        if is_local && let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            let mut joined = home.to_string_lossy().trim_end_matches('/').to_owned();
            joined.push_str(rest);
            return if joined.is_empty() {
                "/".to_owned()
            } else {
                joined
            };
        }
        return dir_prefix.to_owned();
    }
    let base = cwd.trim_end_matches('/');
    if base.is_empty() {
        format!("/{dir_prefix}")
    } else {
        format!("{base}/{dir_prefix}")
    }
}

/// Bounded local POSIX directory scan without following symbolic links (R5).
fn list_local_path_entries(dir: &str, max_scan: usize) -> Option<(Vec<(String, bool)>, bool)> {
    let reader = std::fs::read_dir(dir).ok()?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for item in reader {
        let Ok(entry) = item else {
            continue;
        };
        if entries.len() >= max_scan {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        // `file_type()` never follows symbolic links (lstat), matching R5's rule
        // against probing symlink targets during completion.
        let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        entries.push((name, is_dir));
    }
    Some((entries, truncated))
}

fn path_completion_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RT: std::sync::OnceLock<Option<tokio::runtime::Runtime>> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("shellune-path-complete")
            .build()
            .ok()
    })
    .as_ref()
}

/// Bounded remote SFTP directory listing for SSH sessions (R5).
async fn list_remote_sftp_path_entries(
    transport: SharedSshTransport,
    dir: String,
    max_scan: usize,
) -> Option<(Vec<(String, bool)>, bool)> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let fut = async move {
        let result = async {
            let client = transport.open_sftp().await.ok()?;
            // R5 forbids probing symlink targets one by one during completion.
            let listing = client
                .list_dir_without_symlinks(&dir, max_scan)
                .await
                .ok()?;
            let entries = listing
                .entries
                .into_iter()
                .filter(|entry| entry.name() != "." && entry.name() != "..")
                .map(|entry| {
                    let is_dir = matches!(entry.kind(), shellune_core::FileKind::Directory);
                    (entry.name().to_owned(), is_dir)
                })
                .collect();
            Some((entries, listing.truncated))
        }
        .await;
        let _ = tx.send(result);
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        let rt = path_completion_runtime()?;
        rt.spawn(fut);
    }
    rx.await.ok().flatten()
}

fn escape_unquoted_posix_suffix(suffix: &str) -> String {
    let mut out = String::with_capacity(suffix.len());
    for ch in suffix.chars() {
        if matches!(
            ch,
            ' ' | '\t'
                | '\\'
                | '\''
                | '"'
                | '$'
                | '`'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | ';'
                | '&'
                | '|'
                | '<'
                | '>'
                | '*'
                | '?'
                | '#'
                | '!'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn build_path_candidates(
    entries: Vec<(String, bool)>,
    entry_prefix: &str,
    quote: shellune_terminal::PathTokenQuote,
    directories_only: bool,
    max_candidates: usize,
) -> Vec<PathCandidate> {
    let show_hidden = entry_prefix.starts_with('.');
    let mut matched: Vec<(String, bool)> = entries
        .into_iter()
        .filter(|(name, is_dir)| {
            if directories_only && !*is_dir {
                return false;
            }
            if !show_hidden && name.starts_with('.') {
                return false;
            }
            name.starts_with(entry_prefix)
        })
        .collect();
    matched.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    matched
        .into_iter()
        .take(max_candidates)
        .filter_map(|(name, is_dir)| {
            let remainder = name.strip_prefix(entry_prefix)?;
            let mut insert_suffix = match quote {
                shellune_terminal::PathTokenQuote::None => escape_unquoted_posix_suffix(remainder),
                shellune_terminal::PathTokenQuote::Single
                | shellune_terminal::PathTokenQuote::Double => remainder.to_owned(),
            };
            if is_dir {
                insert_suffix.push('/');
            }
            if insert_suffix.is_empty() {
                return None;
            }
            Some(PathCandidate {
                name,
                is_dir,
                insert_suffix,
            })
        })
        .collect()
}

/// What a pane's reader waits on between drains.
enum Ready {
    Ssh(shellune_ssh::OutputReady),
    Telnet(shellune_telnet::OutputReady),
    #[cfg_attr(test, allow(dead_code))]
    Local(shellune_terminal::LocalOutputReady),
}

impl Ready {
    async fn wait(&self) {
        match self {
            Self::Ssh(ready) => ready.wait().await,
            Self::Telnet(ready) => ready.wait().await,
            Self::Local(ready) => ready.wait().await,
        }
    }
}

/// A paste held until the user confirms the session it names.
struct PendingPaste {
    text: String,
    /// The session label captured when the paste was offered.
    target: String,
    /// Whether the text is a saved command that runs once it is confirmed (R6).
    ///
    /// A confirmation is asked for the same reason either way — the text is multi-line or
    /// high-risk — but what happens after it differs: a paste is only typed, a command is
    /// typed and submitted.
    execute: bool,
    /// Whether the answer goes to every pane of the broadcast group (R1).
    ///
    /// Set when the paste or the saved command was offered while this pane was
    /// broadcasting, so one dialog answers for all of them: confirming hands the text
    /// to the window for the other members, cancelling writes nothing anywhere.
    broadcast: bool,
    /// Optional inter-line delay in ms when sending a multi-line snippet line by line (R6).
    line_delay_ms: Option<u32>,
}

/// Active segmented line-by-line snippet sending queue on one terminal pane (R6).
struct LineSender {
    id: u64,
    lines: Vec<String>,
    sent: usize,
    broadcast: bool,
}

/// One resolved directory/file candidate for async path completion (R5).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PathCandidate {
    name: String,
    is_dir: bool,
    insert_suffix: String,
}

/// Bounded debounced async path completion state on one terminal pane (R5).
#[derive(Default)]
struct PathCompletionState {
    generation: u64,
    token_key: String,
    candidates: Vec<PathCandidate>,
    selected: usize,
    truncated: bool,
    dismissed_key: Option<String>,
}

/// One stop of the find bar's keyboard order (ADR-6).
///
/// Tab walks them in this order and Shift+Tab walks back; the clear control only
/// exists while the query is not empty, so it is skipped then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchPart {
    /// The query field; Enter steps to the next match, as it always has.
    #[default]
    Query,
    /// The previous-match button.
    Previous,
    /// The next-match button.
    Next,
    /// The case switch.
    Case,
    /// The regex switch.
    Regex,
    /// Toggle between this pane and the current window.
    Window,
    /// The clear button, present only while the query holds text.
    Clear,
    /// The close button.
    Close,
}

/// Which of the command blocks panel's menus a frame drew (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BlockMenusDrawn {
    /// The open details' "More" menu.
    more: bool,
    /// The folded filters' list.
    filters: bool,
}

/// One stop of the command blocks panel's keyboard order (ADR-6).
///
/// The order is the filters, then the row list, then the detail actions of an open
/// block. Tab walks the sections, the arrows walk inside one, and Escape steps back
/// out of the details towards the grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlocksPart {
    /// On the filter row; the number is the filter the keyboard is on.
    #[default]
    Filters,
    /// On the row list; the row is [`TerminalPane::block_row`].
    Rows,
    /// On the detail actions: run again, send to the assistant when it is on, and
    /// "More". The number indexes [`TerminalPane::detail_actions`].
    Detail(usize),
    /// In the open "More" menu of the details: the copies and the note. The number
    /// indexes [`TerminalPane::detail_menu_items`] (R5).
    DetailMenu(usize),
}

/// What the assistant is asked about a failed command (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockAiIntent {
    /// Why it failed.
    Explain,
    /// How to fix it.
    Fix,
}

/// The failed command the hint over the grid is about (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FailureHint {
    pub(crate) id: CommandBlockId,
    pub(crate) code: i32,
}

/// Whether an exit status is one the failure hint offers help for (R2): a
/// non-zero exit that is not the interrupt (130) a person pressed Ctrl+C for.
pub(crate) const fn hint_worthy_failure(status: BlockStatus) -> Option<i32> {
    match status {
        BlockStatus::Exited(code) if code != 0 && code != 130 => Some(code),
        _ => None,
    }
}

/// One action standing in the open details (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailAction {
    /// Send the command again, through the same checks as ever.
    Rerun,
    /// Send the block to the assistant.
    AskAi,
    /// Ask the assistant why a failed block failed, at once (R2).
    Explain,
    /// Ask the assistant for a fix of a failed block, at once (R2).
    Fix,
    /// Open the menu of the copies and the note.
    More,
}

/// One command of the details' "More" menu (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailMenuItem {
    EditCommand,
    CopyCommand,
    CopyOutput,
    CopyBoth,
    SaveNote,
}

/// Where a panel's floating menu opens beside the control that opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PopoverPlace {
    /// Aligned to the control's right edge rather than its left.
    right: bool,
    /// Above the control rather than below it.
    upward: bool,
}

/// The five filters in their drawn order, so a key can walk them.
const BLOCK_FILTERS: [BlockFilter; 5] = [
    BlockFilter::All,
    BlockFilter::Running,
    BlockFilter::Unknown,
    BlockFilter::Failed,
    BlockFilter::ExitedZero,
];

/// What one virtualized row needs before it is visible, snapshotted when the id
/// list is built (R5).
///
/// Neither the command nor the output is here on purpose: caching either for every
/// matched block would multiply text the book keeps bounded. A row fetches only its
/// command when the virtualized list actually builds that row.
type BlockRowData = CommandBlockMeta;

/// One row the virtualized list is actually building: its cached metadata, the
/// command fetched only for this visible row, and how the keyboard/details mark it.
struct VisibleBlockRow<'a> {
    row: &'a BlockRowData,
    command: String,
    selected: bool,
    details_open: bool,
}

/// The height-capped panel's scroll state. Detail sections are direct children of
/// that scroll element so keyboard focus can use their measured child bounds (R4).
struct BlockPanelScrolling {
    panel: gpui::ScrollHandle,
}

impl BlockPanelScrolling {
    fn new() -> Self {
        Self {
            panel: gpui::ScrollHandle::new(),
        }
    }
}

/// The cached id list of the block panel, keyed by everything that rebuilds it
/// (R5): while blocks, query, filter and switches are unchanged the same rows are
/// drawn without touching the block book again.
struct ListedIds {
    generation: u64,
    query: String,
    filter: BlockFilter,
    options: SearchOptions,
    rows: Result<std::sync::Arc<Vec<BlockRowData>>, shellune_terminal::core::SearchFailure>,
}

/// One row of a pane menu: a divider, a stated-not-pressed row, or a command (ADR-5).
///
/// The keyboard cursor indexes into the row list, so its position is also the child
/// index the menu's scroll handle scrolls into view; rows that cannot be activated
/// are skipped by every cursor move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuRow {
    /// The hairline between groups.
    Divider,
    /// A command row of the right-click menu, with whether it can be activated.
    Context(ContextCommand, bool),
    /// A command row of the tools menu, with whether it can be activated.
    Tool(ToolCommand, bool),
    /// The "Split" row of the right-click menu, which opens the submenu of the ways to
    /// split this pane (ADR-1).
    Submenu,
}

/// A command of the right-click menu. The click and the keyboard activate the same
/// command through the same function, so the two paths cannot diverge (ADR-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextCommand {
    OpenLink,
    CopyLink,
    Copy,
    Paste,
    SelectAll,
    Search,
    JumpBottom,
    Clear,
    AskAi,
    SaveToNote,
    Highlight,
    SplitRight,
    SplitDown,
    /// Choose what opens in the split on the right.
    SplitRightWith,
    /// Choose what opens in the split below.
    SplitDownWith,
}

/// A command of the tools menu (the pane's own "more" menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolCommand {
    Mode,
    Copy,
    FontDecrease,
    FontIncrease,
    FontReset,
}

/// One control of a terminal's font row in a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontStep {
    /// One size smaller.
    Decrease,
    /// Back to the default size.
    Reset,
    /// One size larger.
    Increase,
}

/// Moves a menu cursor by `delta` rows (sign is the direction), skipping rows that
/// cannot be activated and wrapping at either end; `None` starts at the first or the
/// last selectable row (ADR-5).
fn step_menu_cursor(current: Option<usize>, selectable: &[bool], delta: isize) -> Option<usize> {
    let len = selectable.len();
    if len == 0 || !selectable.iter().any(|row| *row) {
        return None;
    }
    let first = selectable.iter().position(|row| *row)?;
    let last = selectable.iter().rposition(|row| *row)?;
    let Some(start) = current.filter(|index| *index < len && selectable[*index]) else {
        return Some(if delta < 0 { last } else { first });
    };
    let step = if delta < 0 { len - 1 } else { 1 };
    let mut index = start;
    for _ in 0..len {
        index = (index + step) % len;
        if selectable[index] {
            return Some(index);
        }
    }
    Some(start)
}

/// An explicit window result must still match the same span after its pane
/// becomes visible. An edited pane query may move to the next match.
#[derive(Clone, Copy)]
enum SearchMark {
    Pane(SearchAnchor),
    Window { anchor: SearchAnchor, length: usize },
    Stale,
}

/// What the find bar says beside the query (R1).
///
/// Exactly one of these is drawn, so "nothing matched" and "this pattern is broken"
/// never look alike, and an empty query claims neither of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchNote {
    /// The query is empty, so no count is claimed.
    Silent,
    /// The place the viewport is at, counted from one, of how many matched.
    Position {
        /// One-based position among the matches.
        position: usize,
        /// How many places matched.
        total: usize,
    },
    /// The query matched nothing.
    Empty,
    /// The selected window result no longer matches in the visible grid.
    Stale,
    /// Output arrived that has not been counted yet; the numbers are the last count.
    Updating {
        /// One-based position among the last counted matches, zero when none.
        position: usize,
        /// How many places matched at the last count.
        total: usize,
    },
    /// The match the reader was on has been dropped by the scrollback limit; the
    /// numbers are what is still kept.
    Evicted {
        /// One-based position among the kept matches, zero when none is left.
        position: usize,
        /// How many kept places match.
        total: usize,
    },
    /// The expression could not be read; the reason is the engine's own words.
    Invalid(String),
}

/// What the find bar is showing, for tests that assert what a person reads there.
///
/// It is the same state the bar draws from, so a test cannot pass on a number the
/// user would never see.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchBarState {
    /// Whether the bar is open.
    pub open: bool,
    /// Whether typed text edits the query rather than reaching the shell.
    pub focused: bool,
    /// The query as typed.
    pub query: String,
    /// Whether the case switch is on.
    pub case_sensitive: bool,
    /// Whether the query is read as an expression.
    pub regex: bool,
    /// What the bar says beside the query.
    pub note: SearchNote,
    /// How many command blocks the list below the bar is drawing.
    pub blocks: usize,
}

struct ActiveLog {
    writer: SessionLog,
    started: std::time::Instant,
    // Cancels the timer on every stop, including a pane dropped by a reconnect.
    _tick: gpui::Task<()>,
}

impl TerminalPane {
    /// Wraps a local process after its PTY has opened on the background executor.
    #[allow(clippy::too_many_arguments)]
    pub fn from_local(
        shell: LocalShell,
        session: LocalSession,
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        let core = new_core(
            grid,
            shellune_terminal::DEFAULT_SCROLLBACK,
            terminal_appearance,
            font_size,
        );
        let environment_notes = session.environment().notes().to_vec();
        let mut pane = Self {
            tag,
            core,
            source: Some(PaneSource::Local(session)),
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Local(shell),
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes,
            serial: None,
        };
        pane.start_polling(cx);
        pane
    }

    /// Wraps a live remote session in a pane.
    ///
    /// The session has already reached the remote shell, so the pane starts live:
    /// everything from here on is the same grid, selection, scrollback and input
    /// encoding a local shell uses.
    #[allow(clippy::too_many_arguments)]
    pub fn start_remote(
        session: RemoteSession,
        tag: EventTag,
        target: impl Into<String>,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        let target = target.into();
        let core = new_core(
            grid,
            shellune_terminal::DEFAULT_SCROLLBACK,
            terminal_appearance,
            font_size,
        );
        let mut pane = Self {
            tag,
            core,
            source: Some(PaneSource::Remote(session)),
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Remote { target },
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: None,
        };
        pane.start_polling(cx);
        pane
    }

    /// Wraps a live Telnet session in a pane (R6).
    ///
    /// The stream is already open, so the pane starts live: the grid, selection,
    /// scrollback, session log and input encoding are the ones every terminal uses,
    /// and a resize reaches the device as NAWS.
    #[allow(clippy::too_many_arguments)]
    pub fn start_telnet(
        link: crate::app::telnet::TelnetLink,
        tag: EventTag,
        target: impl Into<String>,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        let target = target.into();
        let core = new_core(
            grid,
            shellune_terminal::DEFAULT_SCROLLBACK,
            terminal_appearance,
            font_size,
        );
        let mut pane = Self {
            tag,
            core,
            source: Some(PaneSource::Telnet(link)),
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Telnet { target },
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: None,
        };
        pane.start_polling(cx);
        pane
    }

    /// Wraps an additional multiplexed SSH shell channel opened via
    /// [`SharedSshTransport::open_additional_shell`] in a live terminal pane (R10).
    #[allow(clippy::too_many_arguments)]
    pub fn start_shared_shell(
        session: ShellSession,
        tag: EventTag,
        target: impl Into<String>,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        let target = target.into();
        let core = new_core(
            grid,
            shellune_terminal::DEFAULT_SCROLLBACK,
            terminal_appearance,
            font_size,
        );
        let mut pane = Self {
            tag,
            core,
            source: Some(PaneSource::SharedShell(session)),
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Remote { target },
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: None,
        };
        pane.start_polling(cx);
        pane
    }

    /// Returns the currently active serial device path for this pane, if any (R11).
    #[must_use]
    pub fn serial_device(&self) -> Option<&str> {
        self.serial
            .as_ref()
            .map(SerialPane::device)
            .filter(|device| !device.is_empty())
    }

    /// Current formatted serial line settings summary, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn serial_settings_for_test(&self) -> String {
        self.serial
            .as_ref()
            .map(|s| s.settings().to_owned())
            .unwrap_or_default()
    }

    /// Returns the live [`SharedSshTransport`] backing this terminal pane, if any (R10).
    #[must_use]
    pub fn shared_ssh_transport(&self) -> Option<SharedSshTransport> {
        if !self.state.accepts_input() {
            return None;
        }
        match self.source.as_ref()? {
            PaneSource::Remote(session) => session.shared_transport(),
            PaneSource::Chain(session) => session.shared_transport(),
            PaneSource::SharedShell(session) => session.shared_transport(),
            PaneSource::Local(_) | PaneSource::Serial(_) | PaneSource::Telnet(_) => None,
        }
    }

    /// Wraps a live jump chain in a pane.
    ///
    /// The target shell is already running. Later output and a later failure use the
    /// same grid as a direct session; a chain failure keeps the hop in its own text.
    #[allow(clippy::too_many_arguments)]
    pub fn start_chain(
        session: ChainSession,
        tag: EventTag,
        target: impl Into<String>,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        let target = target.into();
        let core = new_core(
            grid,
            shellune_terminal::DEFAULT_SCROLLBACK,
            terminal_appearance,
            font_size,
        );
        let mut pane = Self {
            tag,
            core,
            source: Some(PaneSource::Chain(session)),
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Remote { target },
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: None,
        };
        pane.start_polling(cx);
        pane
    }

    /// Opens the serial device a saved record names and wraps it in a pane (R21).
    ///
    /// A device that will not open is still a pane, and that is deliberate: the reason
    /// the platform gave, the settings that were asked for and the port list are what
    /// the user needs, and a tab that vanished would leave them with nothing to act on.
    /// The state is [`PaneState::Failed`], never [`PaneState::Live`], so nothing here is
    /// drawn as a connected terminal.
    #[allow(clippy::too_many_arguments)]
    pub fn from_serial(
        target: &SerialTarget,
        opened: Result<SerialLink, String>,
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::serial_skeleton(
            target.device(),
            target.config().summary(),
            target.local_echo(),
            target.newline(),
            tag,
            grid,
            font_size,
            terminal_appearance,
            locale,
            cx,
        );
        match opened {
            Ok(link) => {
                pane.source = Some(PaneSource::Serial(link));
                pane.state = PaneState::Live;
                pane.init_serial_signals();
            }
            Err(reason) => {
                // The list is asked at the moment of failure, so the card can say what
                // *is* attached while the record names what is not. It is asked once and
                // kept until the refresh control is used.
                if let Some(serial) = pane.serial.as_mut() {
                    serial.refresh_ports_for(locale);
                    serial.set_note_with_tone(Some(reason.clone()), Tone::Danger);
                }
                pane.state = PaneState::Failed(SessionFailure::ConnectionFailed { reason });
            }
        }
        pane.start_polling(cx);
        pane
    }

    /// A serial pane whose session is already open.
    ///
    /// The tests drive the real path with a real [`SerialLink`] - reader, writer,
    /// bounded queue, close - over an in-memory port, because this machine has no
    /// serial device and no virtual pair. Nothing in the application opens a port this
    /// way: a saved record always goes through [`SerialLink::open`].
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn start_serial_with(
        link: SerialLink,
        device: &str,
        settings: &str,
        local_echo: bool,
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::serial_skeleton(
            device,
            settings.to_owned(),
            local_echo,
            NewlineFormat::AsTyped,
            tag,
            grid,
            font_size,
            terminal_appearance,
            locale,
            cx,
        );
        pane.source = Some(PaneSource::Serial(link));
        pane.state = PaneState::Live;
        pane.init_serial_signals();
        pane.start_polling(cx);
        pane
    }

    /// The empty shell both serial constructors start from.
    #[allow(clippy::too_many_arguments)]
    fn serial_skeleton(
        device: &str,
        settings: String,
        local_echo: bool,
        newline: NewlineFormat,
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        Self {
            tag,
            core: new_core(
                grid,
                shellune_terminal::DEFAULT_SCROLLBACK,
                terminal_appearance,
                font_size,
            ),
            source: None,
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Serial {
                device: device.to_owned(),
            },
            // Nothing is live until a link exists: the constructors above either set a
            // source and this to Live, or leave both and report the reason.
            state: PaneState::Failed(SessionFailure::ConnectionFailed {
                reason: "the device has not been opened".to_owned(),
            }),
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: Some(SerialPane::with_format(
                device, settings, local_echo, newline,
            )),
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
        }
    }

    /// A serial pane with no session behind it, for the capture probe (R21).
    ///
    /// The same pane the application draws for a live port - the same strip, the same
    /// bar, the same grid - with no device: the bytes the caller supplies stand in for
    /// what a device would have sent, and [`PaneState`] says which state is being
    /// captured. Nothing here opens a port, so a shot taken with it proves what the
    /// interface looks like and nothing about a device.
    #[cfg(feature = "ui-capture")]
    #[allow(clippy::too_many_arguments)]
    pub fn serial_without_device(
        device: &str,
        settings: &str,
        local_echo: bool,
        state: PaneState,
        ports: PortScan,
        note: Option<String>,
        content: &[u8],
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::serial_skeleton(
            device,
            settings.to_owned(),
            local_echo,
            NewlineFormat::AsTyped,
            tag,
            grid,
            font_size,
            terminal_appearance,
            locale,
            cx,
        );
        pane.state = state;
        if let Some(serial) = pane.serial.as_mut() {
            serial.show_ports(ports);
            serial.set_note_with_tone(note, Tone::Warning);
        }
        if !content.is_empty() {
            let effects = pane.core.feed(content);
            pane.apply_effects(effects, cx);
            pane.recount_after_output();
        }
        pane
    }
    /// Shuts the source down because the user closed it.
    ///
    /// The last screen stays on display: dropping the grid on close would hide what
    /// was on it, and the pane reports that it is no longer live either way.
    ///
    /// What the close left behind is returned as well as kept: the note belongs on
    /// the pane for as long as it is drawn, and the window needs the same sentence for
    /// the moment the pane is dropped - a tab that disappears with the reason still
    /// inside it says nothing to anyone (R7, R21).
    pub fn close(&mut self, cx: &mut Context<Self>) -> Option<CloseNotice> {
        self.discard_protocol_writes();
        // A transfer in the stream ends with the stream; its files are not done (R8).
        self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
        // A paste or saved command still waiting for an answer goes with the source:
        // the flag the window's dialog reads is cleared here, so a confirm after the
        // close finds nothing to write and cannot send bytes into a closed session
        // (R7). The answer the user never gave is not an answer.
        self.set_pending_paste(None);
        // The log is written to the end of what arrived before the source goes (R3).
        drop(self.log.take());
        // Image textures live in the window's atlas, not in the pane: they are let
        // go with it, or a window that opens and closes terminals keeps them (R4).
        for (_, image) in self.image_cache.get_mut().drain() {
            cx.drop_image(image.render, None);
        }
        let mut closed = None;
        let mut notes = Vec::new();
        match self.source.as_mut() {
            Some(PaneSource::Serial(link)) => {
                let report = link.close_for(self.locale);
                closed = self.keep_close_note(&report);
            }
            Some(source) => notes = source.close(self.locale),
            None => {}
        }
        self.source = None;
        self.line_sender = None;
        self.stop_polling(cx);
        if self.state.accepts_input() {
            self.state = close_state(&self.origin, &notes);
        }
        // What the close could not end is handed back even when the pane keeps
        // drawing its own failure: the caller that drops the pane in the same
        // breath takes every surface the sentence could have stayed on, so the
        // window must be able to say it instead (R7).
        if !notes.is_empty() {
            closed = Some(CloseNotice {
                target: self.origin.label().to_owned(),
                note: notes.join("; "),
            });
        }
        cx.notify();
        closed
    }

    /// Ends the current serial connection and releases its port (R17, R21).
    ///
    /// A device that went away, a read that failed and a close all end the connection,
    /// and the writer thread together with the queue of bytes waiting for the device
    /// must not outlive it: until the port is released the driver keeps the line open,
    /// so the next open of the same device fails for a reason nothing on screen explains.
    ///
    /// The pane still names the device and any existing failure, and
    /// the sentence about what remained is the one a close states.
    pub fn release_serial(&mut self, cx: &mut Context<Self>) -> Option<CloseNotice> {
        self.serial.as_ref()?;
        // A ZMODEM or trzsz transfer cannot outlive the link it ran on: the window's
        // in-place reconnect releases the port before the next open, and the transfer
        // must not keep the keyboard (or write into no link) for that long (R8).
        self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
        // Protocol answers belong to the link that was open when their queries were
        // read. Releasing the port ends that link even when the tab stays behind for
        // a reconnect, so neither the bytes nor their retry may cross into the next
        // session. This runs before matching the source: a link may already be gone
        // while its refused answer is still queued.
        self.discard_protocol_writes();
        if let Some(report) = self.stop_log(cx) {
            cx.emit(PaneRequest::LogEnded(report));
        }
        let Some(PaneSource::Serial(link)) = self.source.as_mut() else {
            return None;
        };
        let report = link.close_for(self.locale);
        self.source = None;
        self.line_sender = None;
        // A reopen can take time. No input may be accepted in the gap.
        if self.state.accepts_input() {
            self.state = PaneState::Exited {
                report: ExitReport::Clean,
            };
            self.forget_program_title();
        }
        self.stop_polling(cx);
        if let Some(serial) = self.serial.as_mut() {
            serial.set_modem_status(None);
            serial.clear_modem_poll_timer();
        }
        let closed = self.keep_close_note(&report);
        cx.notify();
        closed
    }

    /// Releases the serial port without closing this tab, leaving the pane ready to reconnect.
    pub fn disconnect_serial(&mut self, cx: &mut Context<Self>) {
        if self.serial.is_none() || !self.state.accepts_input() {
            return;
        }
        let _ = self.release_serial(cx);
        self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
        self.forget_program_title();
        if let Some(serial) = self.serial.as_mut() {
            serial.refresh_ports_for(self.locale);
        }
        self.line_sender = None;
        self.state = PaneState::Exited {
            report: ExitReport::Clean,
        };
        cx.notify();
    }

    /// Reconnects this serial pane in-place with a newly opened link (or records the open failure).
    #[cfg(test)]
    pub fn reconnect_serial_with(
        &mut self,
        device: &str,
        opened: Result<SerialLink, String>,
        cx: &mut Context<Self>,
    ) {
        self.reconnect_serial_with_settings(device, None, opened, cx);
    }

    /// Reconnects this serial pane in-place and updates the displayed line settings (R11).
    pub fn reconnect_serial_with_settings(
        &mut self,
        device: &str,
        settings: Option<&str>,
        opened: Result<SerialLink, String>,
        cx: &mut Context<Self>,
    ) {
        if self.serial.is_none() {
            return;
        }
        // A transfer that ran on the old link ends with it, as a disconnect ends it: its
        // files fail and the keyboard is the terminal's again before the next link opens.
        self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
        let _ = self.release_serial(cx);
        // The program that named the old link's window is not on the new one, so a
        // title it sends again after the reconnect is news, not a repeat.
        self.forget_program_title();
        self.origin = PaneOrigin::Serial {
            device: device.to_owned(),
        };
        if let Some(serial) = self.serial.as_mut() {
            serial.set_device(device);
            if let Some(settings) = settings {
                serial.set_settings(settings);
            }
        }
        match opened {
            Ok(link) => {
                self.source = Some(PaneSource::Serial(link));
                self.state = PaneState::Live;
                if let Some(serial) = self.serial.as_mut() {
                    serial.clear_note();
                }
                self.init_serial_signals();
                self.start_polling(cx);
            }
            Err(reason) => {
                if let Some(serial) = self.serial.as_mut() {
                    serial.refresh_ports_for(self.locale);
                    serial.set_note_with_tone(Some(reason.clone()), Tone::Danger);
                }
                self.line_sender = None;
                self.state = PaneState::Failed(SessionFailure::ConnectionFailed { reason });
            }
        }
        cx.notify();
    }

    /// Initializes DTR/RTS/flow metadata and performs an initial quiet modem-status read.
    fn init_serial_signals(&mut self) {
        let Some(PaneSource::Serial(link)) = self.source.as_ref() else {
            return;
        };
        let hardware_flow = link.flow() == shellune_serial::FlowControl::Hardware;
        if let Some(serial) = self.serial.as_mut() {
            serial.set_hardware_flow(hardware_flow);
            serial.set_dtr(true);
            serial.set_rts(true);
            serial.set_modem_status(None);
            serial.set_modem_status_supported(true);
            serial.clear_modem_poll_timer();
        }
        let _ = self.poll_serial_modem_status();
    }

    /// Quietly polls CTS/DSR/DCD/RI from the active serial link and returns whether the
    /// cached state changed.
    fn poll_serial_modem_status(&mut self) -> bool {
        let Some(PaneSource::Serial(link)) = self.source.as_ref() else {
            return false;
        };
        let result = link.modem_status(self.locale);
        let Some(serial) = self.serial.as_mut() else {
            return false;
        };
        serial.note_modem_polled();
        match result {
            Ok(status) => {
                let changed =
                    serial.modem_status() != Some(status) || !serial.modem_status_supported();
                serial.set_modem_status(Some(status));
                serial.set_modem_status_supported(true);
                changed
            }
            Err(_) => {
                let changed = serial.modem_status().is_some() || serial.modem_status_supported();
                serial.set_modem_status(None);
                serial.set_modem_status_supported(false);
                changed
            }
        }
    }

    /// Sends a serial BREAK signal on the active port.
    pub fn send_serial_break(&mut self, cx: &mut Context<Self>) {
        let result = match self.source.as_ref() {
            Some(PaneSource::Serial(link)) => link.send_break(self.locale),
            _ => return,
        };
        if let Some(serial) = self.serial.as_mut() {
            match result {
                Ok(()) => {
                    serial.say_with_tone(self.locale.strings().serial_break_sent, Tone::Positive)
                }
                Err(reason) => serial.say_with_tone(reason, Tone::Danger),
            }
        }
        cx.notify();
    }

    /// Asserts or deasserts DTR on the active serial port without interrupting the session
    /// when the driver refuses.
    pub fn set_serial_dtr(&mut self, level: bool, cx: &mut Context<Self>) {
        let result = match self.source.as_ref() {
            Some(PaneSource::Serial(link)) => link.set_dtr(level, self.locale),
            _ => return,
        };
        match result {
            Ok(()) => {
                if let Some(serial) = self.serial.as_mut() {
                    serial.set_dtr(level);
                }
                let _ = self.poll_serial_modem_status();
            }
            Err(reason) => {
                if let Some(serial) = self.serial.as_mut() {
                    serial.say_with_tone(reason, Tone::Warning);
                }
            }
        }
        cx.notify();
    }

    /// Toggles DTR on the active serial port.
    pub fn toggle_serial_dtr(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.serial.as_ref().map(SerialPane::dtr) else {
            return;
        };
        self.set_serial_dtr(!current, cx);
    }

    /// Asserts or deasserts RTS on the active serial port; refuses with a localized notice
    /// while keeping the session open when RTS/CTS hardware flow control owns RTS or the
    /// driver does not support RTS control.
    pub fn set_serial_rts(&mut self, level: bool, cx: &mut Context<Self>) {
        let result = match self.source.as_ref() {
            Some(PaneSource::Serial(link)) => link.set_rts(level, self.locale),
            _ => return,
        };
        match result {
            Ok(()) => {
                if let Some(serial) = self.serial.as_mut() {
                    serial.set_rts(level);
                }
                let _ = self.poll_serial_modem_status();
            }
            Err(reason) => {
                if let Some(serial) = self.serial.as_mut() {
                    serial.say_with_tone(reason, Tone::Warning);
                }
            }
        }
        cx.notify();
    }

    /// Toggles RTS on the active serial port.
    pub fn toggle_serial_rts(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.serial.as_ref().map(SerialPane::rts) else {
            return;
        };
        self.set_serial_rts(!current, cx);
    }

    /// Explicitly reads modem input status lines (CTS/DSR/DCD/RI) and surfaces a localized
    /// warning note if unsupported or failing, while keeping the session open.
    pub fn refresh_serial_modem_status(&mut self, cx: &mut Context<Self>) {
        let result = match self.source.as_ref() {
            Some(PaneSource::Serial(link)) => link.modem_status(self.locale),
            _ => return,
        };
        if let Some(serial) = self.serial.as_mut() {
            serial.note_modem_polled();
            match result {
                Ok(status) => {
                    serial.set_modem_status(Some(status));
                    serial.set_modem_status_supported(true);
                }
                Err(reason) => {
                    serial.set_modem_status(None);
                    serial.set_modem_status_supported(false);
                    serial.say_with_tone(reason, Tone::Warning);
                }
            }
        }
        cx.notify();
    }

    /// Dismisses the current serial status bar note.
    pub fn dismiss_serial_note(&mut self, cx: &mut Context<Self>) {
        if let Some(serial) = self.serial.as_mut()
            && serial.note().is_some()
        {
            serial.clear_note();
            cx.notify();
        }
    }

    /// Keeps what a close reported, and hands it to the window as well.
    ///
    /// A port the driver did not release is stated as such, and so are the frames that
    /// never left the queue: a session that said nothing would let the next open of the
    /// same port fail for a reason no one can see, or lose a frame the user typed with
    /// no word about it (R17, R21). An older note is replaced, because only one line is
    /// drawn and the newest fact about the line is the true one.
    fn keep_close_note(&mut self, report: &CloseReport) -> Option<CloseNotice> {
        let note = report.note.as_ref()?;
        let held = self.locale.strings().serial_still_held;
        let sentence = if report.released {
            note.clone()
        } else {
            format!("{held}: {note}")
        };
        if let Some(serial) = self.serial.as_mut() {
            let tone = if report.released {
                Tone::Warning
            } else {
                Tone::Danger
            };
            serial.set_note_with_tone(Some(sentence.clone()), tone);
        }
        Some(CloseNotice {
            target: self.serial.as_ref().map_or_else(
                || self.origin.label().to_owned(),
                |serial| serial.device().to_owned(),
            ),
            note: sentence,
        })
    }

    /// A pane with a terminal but no process.
    ///
    /// Tests use this to drive the grid deterministically; the application always
    /// goes through [`TerminalPane::start`]. The capture tool uses the same pane with
    /// bytes it supplies, so a screenshot can show terminal text without a PTY (R2).
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn without_process(
        shell: LocalShell,
        tag: EventTag,
        grid: GridSize,
        font_size: f32,
        terminal_appearance: theme::Appearance,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_size = sanitize_font_size(font_size);
        let grid = grid.clamped();
        Self {
            tag,
            core: new_core(grid, 1000, terminal_appearance, font_size),
            source: None,
            protocol_writes: std::collections::VecDeque::new(),
            inband: crate::app::inband::InbandDriver::default(),
            inband_tick: None,
            protocol_retry: None,
            #[cfg(test)]
            reject_writes: 0,
            origin: PaneOrigin::Local(shell),
            state: PaneState::Live,
            #[cfg(test)]
            sent: Vec::new(),
            font_size,
            base_font_size: sanitize_font_size(font_size),
            cell: CellSize::for_font_size(font_size),
            grid,
            viewport: None,
            focus: cx.focus_handle(),
            drag: None,
            autoscrolling: false,
            scrollbar_drag: false,
            cursor_blink: CursorBlink::default(),
            style_config: TerminalStyleConfig::default(),
            resolved_font: ResolvedTerminalFont::default(),
            font_validated: false,
            font_cache_rev: 0,
            font_revision: 0,
            cached_gpui_font: std::cell::RefCell::new(None),
            measured_cell_key: None,
            mouse_held: None,
            last_report_cell: None,
            menu: None,
            menu_link: None,
            menu_cursor: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_submenu: components::SubmenuState::new(),
            menu_split_row: std::rc::Rc::default(),
            more_scroll: gpui::ScrollHandle::new(),
            blocks_focused: false,
            blocks_part: BlocksPart::default(),
            block_filter_cursor: 0,
            block_filters_folded: std::cell::Cell::new(false),
            block_filter_menu_open: false,
            block_more_open: false,
            block_menus_drawn: std::cell::Cell::new(BlockMenusDrawn::default()),
            block_row: 0,
            block_details: None,
            listed_ids: None,
            block_list_scroll: gpui::UniformListScrollHandle::new(),
            block_output_scroll: gpui::ScrollHandle::new(),
            block_panel_scrolling: BlockPanelScrolling::new(),
            #[cfg(test)]
            block_rows_built: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            listed_ids_searches: std::cell::Cell::new(0),
            #[cfg(test)]
            visible_row_commands: std::cell::Cell::new(0),
            hovered_link: None,
            path_exists_cache: None,
            integration: IntegrationStatus::Unknown,
            remote_bootstrap: RemoteBootstrap::Off,
            remote_bootstrap_timer: None,
            link_armed: false,
            last_hover_position: None,
            last_hover_modifiers: gpui::Modifiers::default(),
            #[cfg(test)]
            opened_urls: Vec::new(),
            marked: None,
            last_copy: None,
            #[cfg(feature = "ui-capture")]
            capture_selection: None,
            #[cfg(feature = "ui-capture")]
            capture_link_hover: false,
            locale,
            poll_task: None,
            pending_paste: None,
            paste_waiting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            line_sender: None,
            next_line_sender_id: 0,
            session_custom_rules: Vec::new(),
            last_recorded_history_block: None,
            reviewed_history: Vec::new(),
            next_history_run: 0,
            menu_highlight: None,
            command_history_enabled: true,
            inline_history_suggestions_enabled: true,
            path_completion_enabled: true,
            sftp_path_completion_enabled: true,
            path_completion: PathCompletionState::default(),
            broadcasting: false,
            ai_enabled: true,
            failure_hint_enabled: true,
            failure_hint: None,
            inline_ai: None,
            inline_ai_next: 0,
            failure_hint_strip: None,
            notes_enabled: true,
            window_search: None,
            search_open: false,
            session_slot: std::cell::RefCell::new(None),
            banner_slot: std::cell::RefCell::new(None),
            banner_focus: std::cell::RefCell::new(None),
            corner_mark: std::cell::RefCell::new(None),
            bar_room: std::cell::Cell::new(BarRoom::default()),
            more_menu: None,
            bar_has_slot: std::cell::Cell::new(false),
            focus_mode: std::cell::Cell::new(false),
            overlay_panel_side: std::cell::Cell::new(OverlayPanelSide::Bottom),
            search_focused: false,
            search_part: SearchPart::Query,
            search_query: String::new(),
            search_field: Self::new_search_field(locale, cx),
            workbench_bar_managed: std::cell::Cell::new(false),
            unified_bar_hidden: std::cell::Cell::new(0),
            search_seed_selected: false,
            search_cursor: 0,
            search_selection: None,
            unseen_output: false,
            search_error: None,
            input_busy: false,
            output_repaint: OutputRepaint::default(),
            output_search_at: None,
            output_search_pending: false,
            search_flush: None,
            search_evicted: false,
            search_hits: Vec::new(),
            search_at: 0,
            search_mark: None,
            search_options: SearchOptions::literal(),
            search_scroll: None,
            scroll_fraction: 0.0,
            scroll_fraction_x: 0.0,
            scroll_gesture_active: false,
            scroll_gesture_pinned: false,
            progress: ProgressTracker::default(),
            block_filter: BlockFilter::All,
            shortcuts: TerminalShortcuts::defaults(),
            attention: TerminalAttention::default(),
            system_notices: Vec::new(),
            log: None,
            automation: AutomationState::default(),
            image_cache: std::cell::RefCell::default(),
            #[cfg(test)]
            painted_images: std::cell::Cell::new(0),
            x11: None,
            agent_forward: None,
            directory: None,
            program_title: None,
            title_changed: false,
            environment_notes: Vec::new(),
            serial: None,
        }
    }

    /// Feeds bytes as if the shell had produced them.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn feed_for_test(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.record_output(bytes);
        let effects = self.core.feed(bytes);
        if !bytes.is_empty() && !self.alternate_screen() && self.core.display_offset() > 0 {
            self.unseen_output = true;
        }
        self.apply_effects(effects, cx);
        self.recount_after_output();
        cx.notify();
    }

    /// Feeds bytes through the path a live session's output takes: the count of an
    /// open find bar is deferred and coalesced instead of recomputed per chunk.
    #[cfg(test)]
    pub fn feed_live_for_test(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let tag = self.tag;
        self.adopt_events(tag, vec![SourceEvent::Data(bytes.to_vec())], cx);
    }

    /// Selects from one viewport cell to another, both included, as a drag would.
    #[cfg(test)]
    pub fn select_for_test(
        &mut self,
        from: (usize, usize),
        to: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        self.core
            .begin_selection(from.0, from.1, Side::Left, SelectionType::Simple);
        self.core.extend_selection(to.0, to.1, Side::Right);
        cx.notify();
    }

    /// The text the current selection holds, as a copy would take it.
    #[cfg(test)]
    #[must_use]
    pub fn selection_text_for_test(&self) -> Option<String> {
        self.core.selection_text()
    }

    /// The session process this pane shows.
    #[must_use]
    pub fn tag(&self) -> EventTag {
        self.tag
    }

    /// Moves the pane to another process of its session: a serial line reopened in
    /// place after its session ended is the next generation of that session, and what
    /// the pane reports from then on belongs to it.
    pub fn retag(&mut self, tag: EventTag) {
        debug_assert_eq!(tag.session, self.tag.session, "a pane keeps its session");
        self.tag = tag;
        self.progress.input = TerminalInputState::default();
    }

    /// What the shell behind this pane is doing.
    #[must_use]
    pub fn state(&self) -> &PaneState {
        &self.state
    }

    /// Current font size.
    #[must_use]
    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Size of one character cell, as the window measured it.
    #[cfg(test)]
    #[must_use]
    pub fn cell_size(&self) -> CellSize {
        self.cell
    }

    /// Snapshots the terminal palette this pane is being drawn in.
    ///
    /// The renderer still resolves colours for the current frame, but protocol answers
    /// must not depend on that frame or on another pane's render pass; they read this
    /// concrete snapshot instead.
    #[cfg(test)]
    pub fn set_terminal_appearance(&mut self, appearance: theme::Appearance) {
        self.core.set_shown_palette(shown_palette(appearance));
    }

    /// Applies updated terminal personalization, cursor, scrollback, theme and
    /// clipboard/right-click settings live to this pane (R7).
    pub fn apply_style_config(
        &mut self,
        mut config: TerminalStyleConfig,
        window_appearance: theme::Appearance,
        cx: &mut Context<Self>,
    ) {
        config.font_family = config
            .font_family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        config.cjk_font_family = config
            .cjk_font_family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        config.line_height = shellune_terminal::sanitize_line_height_ratio(config.line_height);
        config.scrollback = shellune_terminal::sanitize_scrollback(config.scrollback);

        let fonts_changed = self.style_config.font_family != config.font_family
            || self.style_config.cjk_font_family != config.cjk_font_family;
        let ligatures_changed = self.resolved_font.ligatures != config.ligatures;
        // Ligatures change how a run is shaped, not which faces are installed, so the
        // resolved faces stay and only the features follow the switch (R9).
        self.resolved_font.ligatures = config.ligatures;
        let line_height_changed =
            (self.style_config.line_height - config.line_height).abs() >= f32::EPSILON;
        let padding_changed = self.style_config.padding != config.padding;

        if fonts_changed {
            self.font_validated = false;
            self.resolved_font = resolve_terminal_font(
                config.font_family.as_deref(),
                config.cjk_font_family.as_deref(),
                config.ligatures,
                &[],
            );
        }
        if fonts_changed || ligatures_changed {
            self.font_revision = self.font_revision.wrapping_add(1);
            self.measured_cell_key = None;
        }
        self.core.set_scrollback(config.scrollback);
        self.core
            .set_default_cursor_style(shellune_terminal::CursorStyle {
                shape: config.cursor_shape,
                blinking: config.cursor_blink,
            });
        // Switching the blink on shows it at once; switching it off leaves the cursor lit.
        self.wake_cursor(cx);
        self.core
            .set_shown_palette(shown_palette_for_scheme(config.scheme, window_appearance));
        self.style_config = config;
        if line_height_changed {
            self.measured_cell_key = None;
            self.cell = CellSize::for_font_size_with_line_height(
                self.font_size,
                self.style_config.line_height,
            );
            self.core.set_cell_pixels(self.cell.width, self.cell.height);
            if let Some(bounds) = self.viewport {
                self.resize_grid(bounds.size, cx);
            }
        } else if padding_changed && let Some(bounds) = self.viewport {
            self.resize_grid(bounds.size, cx);
        }
        cx.notify();
    }

    /// Forces font validation to re-run against the refreshed process-wide font cache (R12).
    pub fn invalidate_font_resolution(&mut self, cx: &mut Context<Self>) {
        self.font_validated = false;
        self.measured_cell_key = None;
        cx.notify();
    }

    /// The personalization configuration currently applied to this pane.
    #[cfg(test)]
    #[must_use]
    pub fn style_config(&self) -> &TerminalStyleConfig {
        &self.style_config
    }

    /// Resolved font family and fallback chain currently in use by this pane, for the
    /// tests and for the ligature captures' readiness (R9).
    #[cfg(any(test, feature = "ui-capture"))]
    #[must_use]
    pub fn resolved_font(&self) -> &ResolvedTerminalFont {
        &self.resolved_font
    }

    /// Scrollback line limit configured on the underlying terminal core.
    #[cfg(test)]
    #[must_use]
    pub fn scrollback_limit(&self) -> usize {
        self.core.scrollback_limit()
    }

    /// Default cursor style configured on the underlying terminal core.
    #[cfg(test)]
    #[must_use]
    pub fn default_cursor_style(&self) -> shellune_terminal::CursorStyle {
        self.core.default_cursor_style()
    }

    /// Current shown palette used to answer OSC 4/10/11/12 queries.
    #[cfg(test)]
    #[must_use]
    pub fn shown_palette_for_test(&self) -> &ShownPalette {
        self.core.shown_palette()
    }

    /// Whether the right-click context menu is currently open.
    #[cfg(test)]
    #[must_use]
    pub fn context_menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Switches the language of the labels the pane draws itself.
    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        if self.locale != locale {
            self.locale = locale;
            let placeholder = locale.strings().terminal_search;
            self.search_field
                .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
            cx.notify();
        }
    }

    /// Creates and wires the [`crate::app::text_field::TextField`] backing the terminal find bar (R4).
    fn new_search_field(
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<crate::app::text_field::TextField> {
        let placeholder = locale.strings().terminal_search;
        let weak_submit = cx.entity().downgrade();
        let weak_tab = cx.entity().downgrade();
        let field = cx.new(|cx| {
            let mut field = crate::app::text_field::TextField::new(placeholder, cx);
            field.set_bare(true, cx);
            field.set_clear_on_escape(false, cx);
            field.set_bubbles_vertical_arrows(true);
            field.on_submit(move |_text, window, app| {
                let _ = weak_submit.update(app, |pane, cx| {
                    pane.search_field_submit(window, cx);
                });
                false
            });
            field.on_tab(move |shift, window, app| {
                let _ = weak_tab.update(app, |pane, cx| {
                    pane.search_field_tab(shift, window, cx);
                });
                true
            });
            field
        });
        cx.observe(&field, |this, field, cx| {
            this.sync_from_search_field(&field, cx);
        })
        .detach();
        field
    }

    fn search_field_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_search.is_some() {
            self.choose_window_result(window, cx);
        } else {
            self.next_search_hit(cx);
        }
    }

    fn search_field_tab(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.core.shows_command_blocks() && !shift && self.search_part == SearchPart::Close {
            self.search_focused = false;
            self.enter_blocks(cx);
            window.focus(&self.focus);
            cx.notify();
            return;
        }
        self.step_search_part(!shift, cx);
        if self.search_part == SearchPart::Query {
            window.focus(self.search_field.read(cx).focus_handle());
        } else {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// Synchronizes `self.search_query` when the embedded `TextField` changes (R4).
    fn sync_from_search_field(
        &mut self,
        field: &gpui::Entity<crate::app::text_field::TextField>,
        cx: &mut Context<Self>,
    ) {
        let raw = field.read(cx).text().to_owned();
        let sanitized = single_line_query(&raw);
        if sanitized != self.search_query {
            self.search_query = sanitized;
            self.search_cursor = self.search_query.len();
            self.search_selection = None;
            self.search_error = None;
            self.search_evicted = false;
            self.refresh_search(true);
            cx.notify();
        }
    }

    /// Pushes `self.search_query` into the embedded `TextField` when mutated programmatically.
    pub(super) fn sync_to_search_field(&mut self, cx: &mut Context<Self>) {
        let current = self.search_field.read(cx).text().to_owned();
        if current != self.search_query {
            let next = self.search_query.clone();
            self.search_field
                .update(cx, |field, cx| field.set_text(next, cx));
        }
    }

    /// Focuses the find bar's `TextField` input (R4).
    pub(super) fn focus_search_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_focused = true;
        self.search_part = SearchPart::Query;
        window.focus(self.search_field.read(cx).focus_handle());
    }

    /// Synchronizes cached UTF-8 caret and selection offsets from the embedded `TextField`.
    fn sync_search_selection_from_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        let sel = self
            .search_field
            .update(cx, |field, cx| field.selected_text_range(false, window, cx));
        let Some(sel) = sel else {
            return;
        };
        let text = self.search_query.as_str();
        let start = utf16_to_utf8_offset(text, sel.range.start);
        let end = utf16_to_utf8_offset(text, sel.range.end);
        self.search_cursor = if sel.reversed { start } else { end };
        self.search_selection = (start != end).then_some(start..end);
    }

    fn search_field_delete_word_backward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_field
            .update(cx, |field, cx| field.delete_word_backward(cx));
        let field = self.search_field.clone();
        self.sync_from_search_field(&field, cx);
        self.sync_search_selection_from_field(window, cx);
    }

    fn search_field_move_word(
        &mut self,
        forward: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_field
            .update(cx, |field, cx| field.move_word(forward, extend, cx));
        self.sync_search_selection_from_field(window, cx);
    }

    fn search_field_select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_field
            .update(cx, |field, cx| field.select_all(cx));
        self.sync_search_selection_from_field(window, cx);
    }

    fn search_field_kill_to_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        self.sync_search_selection_from_field(window, cx);
        let cut_from = self.normalized_search_selection().map_or_else(
            || self.clamp_char_boundary(self.search_cursor),
            |sel| sel.start,
        );
        let total_utf16 = self.search_query.encode_utf16().count();
        let from_utf16 = utf8_to_utf16_offset(&self.search_query, cut_from);
        if from_utf16 < total_utf16 {
            self.search_field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(from_utf16..total_utf16), "", window, cx);
            });
            self.sync_search_selection_from_field(window, cx);
        }
    }

    fn search_field_kill_to_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        self.sync_search_selection_from_field(window, cx);
        let cut_to = self.normalized_search_selection().map_or_else(
            || self.clamp_char_boundary(self.search_cursor),
            |sel| sel.end,
        );
        let to_utf16 = utf8_to_utf16_offset(&self.search_query, cut_to);
        if to_utf16 > 0 {
            self.search_field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..to_utf16), "", window, cx);
            });
            self.sync_search_selection_from_field(window, cx);
        }
    }

    fn search_field_move_to_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        let total_utf16 = self.search_query.encode_utf16().count();
        self.search_field.update(cx, |field, cx| {
            field.replace_text_in_range(Some(total_utf16..total_utf16), "", window, cx);
        });
        self.sync_search_selection_from_field(window, cx);
    }

    /// Marks whether the enclosing workbench renders a unified bottom status bar
    /// for this pane (suppressing the duplicate per-pane bar, R4).
    pub fn set_workbench_bar_managed(&self, managed: bool) {
        self.workbench_bar_managed.set(managed);
    }

    /// Whether this pane's find bar is currently open.
    #[must_use]
    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    /// Focus handle of the embedded find-bar `TextField`, for focus checks and tests.
    #[cfg(test)]
    #[must_use]
    pub fn search_field_focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.search_field.read(cx).focus_handle().clone()
    }

    /// The grid the pane is showing, for tests that assert the layout.
    #[cfg(test)]
    pub fn grid(&self) -> GridSize {
        self.grid
    }

    /// The visible row the cursor stands on, for tests that assert what is covered.
    #[cfg(test)]
    pub(crate) fn cursor_row_for_test(&self) -> Option<usize> {
        self.core.snapshot().cursor.map(|cursor| cursor.row)
    }

    /// Opens the right-click menu at `position`, the way a right click on the grid
    /// does, for a capture (R6). Nothing in it is run.
    #[cfg(feature = "ui-capture")]
    pub fn capture_open_menu(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.menu_link = self.hit_test_link(position).map(|link| link.url);
        self.menu_submenu.close();
        self.menu = Some(position);
        self.note_menu_highlight();
        cx.notify();
    }

    /// Whether the right-click menu is open, for a capture (R6).
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// The visible grid as text, row by row.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn visible_text(&self) -> Vec<String> {
        self.core.snapshot().text()
    }

    /// The last text the pane put on the clipboard.
    #[cfg(test)]
    pub fn last_copy(&self) -> Option<&str> {
        self.last_copy.as_deref()
    }

    /// The kind of selection being kept, even one that covers nothing yet; `None`
    /// while a press has not begun one.
    #[cfg(test)]
    pub fn selection_kind(&self) -> Option<SelectionType> {
        self.core.selection_kind()
    }

    /// Selects from the first character of `from` to the last of `to`, for a capture
    /// (R4, ADR-5).
    ///
    /// Each end is found in the visible grid - the lowest row that holds it - and taken
    /// on its outer half: the left half of the first character, the right half of the
    /// last, the way a drag from the left half of a character takes it. The request is
    /// kept and laid again after a resize, because a new width clears a selection.
    /// Nothing is copied.
    #[cfg(feature = "ui-capture")]
    pub fn capture_select(
        &mut self,
        from: &'static str,
        to: &'static str,
        kind: SelectionType,
        cx: &mut Context<Self>,
    ) {
        self.capture_selection = Some(CaptureSelection { from, to, kind });
        self.apply_capture_selection();
        cx.notify();
    }

    /// Hovers the highest OSC 8 link on screen, as a pointer resting on it would, so a
    /// capture shows the link's underline and its target without the bottom-corner
    /// target hint covering the very row whose underline is evidence (R1). Nothing is opened.
    #[cfg(feature = "ui-capture")]
    pub fn capture_hover_link(&mut self, cx: &mut Context<Self>) -> bool {
        self.hovered_link = self.capture_scan_link();
        self.capture_link_hover = self.hovered_link.is_some();
        self.link_armed = false;
        cx.notify();
        self.capture_link_hover
    }

    /// Finds the highest OSC 8 link currently visible, in the same viewport rows a
    /// pointer hit-test would use.
    #[cfg(feature = "ui-capture")]
    fn capture_scan_link(&self) -> Option<DetectedLink> {
        let snapshot = self.core.snapshot();
        let found = snapshot
            .rows
            .iter()
            .enumerate()
            .find_map(|(row, rendered)| {
                rendered.links.first().map(|link| (row, link.columns.start))
            });
        found.and_then(|(row, column)| self.core.link_at(row, column))
    }

    /// Re-seats a capture-planted hover after the grid changes size, so the underline
    /// and hint stay on link cells rather than on rows the resize moved.
    #[cfg(feature = "ui-capture")]
    fn apply_capture_hover(&mut self) {
        if self.capture_link_hover {
            self.hovered_link = self.capture_scan_link();
        }
    }

    /// How many images the terminal keeps, for a capture's readiness check (R4).
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_image_count(&self) -> usize {
        self.core.image_count()
    }

    /// Whether a capture's hovered link is still shown.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_link_hovered(&self) -> bool {
        self.hovered_link.is_some()
    }

    /// Lays the selection a capture asked for on the grid as it is now.
    #[cfg(feature = "ui-capture")]
    fn apply_capture_selection(&mut self) {
        let Some(request) = self.capture_selection else {
            return;
        };
        let snapshot = self.core.snapshot();
        let find = |needle: &str| {
            snapshot
                .rows
                .iter()
                .enumerate()
                .rev()
                .find_map(|(row, cells)| columns_of(&cells.cells, needle).map(|span| (row, span)))
        };
        let (Some((from_row, (from_column, _))), Some((to_row, (_, to_column)))) =
            (find(request.from), find(request.to))
        else {
            self.core.clear_selection();
            return;
        };
        self.core
            .begin_selection(from_row, from_column, Side::Left, request.kind);
        self.core.extend_selection(to_row, to_column, Side::Right);
    }

    /// The selected text, without copying it (R6).
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        self.core.selection_text()
    }

    /// Bounded scrollback tail text without mutating active selection or viewport (R6, R8).
    #[must_use]
    pub fn tail_text(
        &self,
        max_lines: usize,
        max_bytes: usize,
    ) -> shellune_terminal::BoundedTerminalText {
        self.core.tail_text(max_lines, max_bytes)
    }

    /// Last working directory reported by the shell via OSC 7, if any.
    #[must_use]
    pub fn directory(&self) -> Option<String> {
        self.core.directory().map(str::to_owned)
    }

    pub(super) fn local_directory_report(&self) -> Option<shellune_terminal::WorkingDirectory> {
        let PaneOrigin::Local(shell) = &self.origin else {
            return None;
        };
        if !self.is_live() || matches!(shell.kind(), shellune_core::LocalShellKind::Wsl { .. }) {
            return None;
        }
        self.core.directory_report().cloned()
    }

    /// Whether the backing session is live and accepts terminal input (R3, R6, R8).
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.state.accepts_input()
    }

    /// Controls whether the right-click context menu shows the AI assistant entry (R1).
    pub fn set_ai_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.ai_enabled != enabled {
            self.ai_enabled = enabled;
            // A failure noted before the assistant went off is not offered when it
            // comes back: only a command that fails from then on raises the hint (R2).
            if !enabled {
                self.failure_hint = None;
                // The inline command card goes with the assistant, and a request
                // still out is cancelled (R3, R7).
                self.close_inline_ai(None, cx);
            }
            cx.notify();
        }
    }

    /// Controls whether the right-click context menu and command block drawer show
    /// Runbook notes capture entries (R1).
    pub fn set_notes_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.notes_enabled != enabled {
            self.notes_enabled = enabled;
            cx.notify();
        }
    }

    /// Bytes the pane sent to the shell.
    #[cfg(test)]
    pub fn sent(&self) -> &[u8] {
        &self.sent
    }

    /// Makes the next `count` session writes refuse all bytes, as a full input budget does.
    #[cfg(test)]
    pub fn reject_next_writes_for_test(&mut self, count: usize) {
        self.reject_writes = count;
    }

    /// Whether protocol answers are still waiting for input capacity.
    #[cfg(test)]
    pub fn protocol_writes_pending_for_test(&self) -> bool {
        !self.protocol_writes.is_empty()
    }

    /// Runs the capacity-recovery retry now.
    #[cfg(test)]
    pub fn flush_protocol_writes_for_test(&mut self, cx: &mut Context<Self>) {
        self.flush_protocol_writes(cx);
    }

    /// Lines the view is scrolled back by.
    #[cfg(test)]
    pub fn display_offset(&self) -> usize {
        self.core.display_offset()
    }

    /// The visible row and the first and last painted grid column of the current
    /// search match, for tests that measure what the floating controls dodge.
    #[cfg(test)]
    pub fn current_match_geometry_for_test(&self) -> Option<(f32, usize, usize)> {
        let row = self.current_match_visible_row()?;
        let (first, last) = self.current_match_columns()?;
        Some((row, first, last))
    }

    /// Lines of scrollback above the screen.
    #[cfg(test)]
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.core.history()
    }

    /// Applies whatever the shell wrote since the last poll.
    ///
    /// The polling task waits on the window's timer, which a test cannot advance, so
    /// a test drives the same call directly.
    #[cfg(test)]
    pub fn pump_once(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(serial) = self.serial.as_mut() {
            serial.clear_modem_poll_timer();
        }
        self.drain_events(cx)
    }

    /// The focus handle the window gives the terminal.
    #[must_use]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// What this pane remembers about its serial line, when it is one (R21).
    ///
    /// The window reads the state through the strip it draws itself; this is what a
    /// test and the capture probe ask for the same facts.
    #[cfg(test)]
    #[must_use]
    pub fn serial(&self) -> Option<&SerialPane> {
        self.serial.as_ref()
    }

    /// Whether this pane is a serial session.
    #[must_use]
    pub fn is_serial(&self) -> bool {
        self.serial.is_some()
    }

    /// Whether the pane still holds a source it can send to, for a test.
    ///
    /// A serial pane whose session is over must answer `false`: while it answers
    /// `true` the writer thread and the send queue are still alive behind a device
    /// nothing is talking over (R21).
    #[cfg(test)]
    #[must_use]
    pub fn holds_source(&self) -> bool {
        self.source.is_some()
    }

    /// Chooses what the Return key sends, from the next send onwards.
    pub fn set_serial_format(&mut self, format: NewlineFormat, cx: &mut Context<Self>) {
        if let Some(serial) = self.serial.as_mut()
            && serial.format() != format
        {
            serial.set_format(format);
            cx.emit(PaneRequest::SerialFormatChanged(format));
            cx.notify();
        }
    }

    /// Turns the local echo on or off.
    pub fn set_serial_echo(&mut self, echo: bool, cx: &mut Context<Self>) {
        if let Some(serial) = self.serial.as_mut()
            && serial.echo() != echo
        {
            serial.set_echo(echo);
            cx.notify();
        }
    }

    /// Asks the system for the serial port list again.
    ///
    /// It is the refresh control whole job: the answer replaces the one on screen
    /// whether it was read or not, so a device that was just plugged in appears and a
    /// device service that came back starts being readable again.
    pub fn refresh_serial_ports(&mut self, cx: &mut Context<Self>) {
        if let Some(serial) = self.serial.as_mut() {
            serial.refresh_ports_for(self.locale);
            cx.notify();
        }
    }

    /// Puts a port list in front of the pane without asking the system.
    ///
    /// The tests use it to drive the situations a machine cannot be made to produce on
    /// demand - a list that could not be read, and an answer with nothing in it - while
    /// the control above stays the only path the application uses.
    #[cfg(test)]
    pub fn show_serial_ports(&mut self, ports: PortScan, cx: &mut Context<Self>) {
        if let Some(serial) = self.serial.as_mut() {
            serial.show_ports(ports);
            cx.notify();
        }
    }

    /// The one line this pane says about its serial line, when it says one.
    #[cfg(test)]
    #[must_use]
    pub fn serial_note(&self) -> Option<&str> {
        self.serial.as_ref().and_then(SerialPane::note)
    }
    /// Increases or decreases the font size by one step.
    pub fn step_font_size(&mut self, larger: bool, cx: &mut Context<Self>) {
        let size = step_font_size(self.font_size, larger);
        self.set_font_size(size, cx);
    }

    /// Lets Kitty images be read from this machine's files and shared memory only
    /// when the pane's source is a shell on this machine (R10).
    ///
    /// SSH, Telnet and serial sessions are refused (`EBADF`) and nothing local is
    /// read: a remote program must never learn what a path on this computer holds.
    fn apply_local_media_policy(&mut self) {
        let local = self
            .source
            .as_ref()
            .is_some_and(PaneSource::runs_on_this_machine);
        self.core.set_allow_local_media(local);
    }

    /// Whether a Kitty image may name a local file or shared memory here, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn allows_local_media_for_test(&self) -> bool {
        self.core.allows_local_media()
    }

    /// Stops reading the source and counts what it delivered.
    ///
    /// The poll loop is what settles a recount it deferred; once it is dropped nothing
    /// else would, and an open bar would say "updating" over an old count for as long
    /// as the pane is drawn. Every path that ends the reading - a close, a disconnect,
    /// a release before a reconnect - comes through here (R5).
    fn stop_polling(&mut self, cx: &mut Context<Self>) {
        self.poll_task = None;
        self.settle_output_search(true, cx);
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        // Every constructor and every reconnect sets the source and then comes here
        // before any of the source's bytes are read, so this is where the terminal
        // learns whether a Kitty image may name a local file or shared memory (R10).
        self.apply_local_media_policy();
        if self.poll_task.is_some() {
            return;
        }
        // A source that says when it has something waits for that; only a serial line,
        // which has no such signal, is polled. An idle shell then wakes nothing.
        let ready = match self.source.as_ref() {
            Some(PaneSource::Remote(session)) => Some(Ready::Ssh(session.output_ready())),
            Some(PaneSource::Chain(session)) => Some(Ready::Ssh(session.output_ready())),
            Some(PaneSource::SharedShell(session)) => Some(Ready::Ssh(session.output_ready())),
            Some(PaneSource::Telnet(link)) => Some(Ready::Telnet(link.output_ready())),
            // GPUI's test executor never fires timers, so the tests have always driven
            // a real shell's output by hand; a wakeup from the PTY's own thread would
            // drain whatever the platform's shell prints in the middle of a test. The
            // wakeup itself is tested where it is made (`pty.rs`).
            #[cfg(not(test))]
            Some(PaneSource::Local(session)) => Some(Ready::Local(session.output_ready())),
            Some(_) => None,
            None => return,
        };
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            let mut search_pending = false;
            // A drain that ran out of time may have left events behind; the next one
            // follows on a timer rather than waiting for a wakeup already spent.
            let mut hurry = false;
            let mut busy = Duration::ZERO;
            loop {
                if hurry && ready.is_some() {
                    // The yield after the busy drain already let input and painting
                    // run; go straight on to what was left behind.
                } else if let Some(ready) = &ready
                    && !search_pending
                {
                    ready.wait().await;
                } else {
                    cx.background_executor().timer(OUTPUT_POLL_INTERVAL).await;
                }
                let started = std::time::Instant::now();
                let result = this.update(cx, |pane, cx| {
                    (pane.drain_events(cx), pane.search_recount_waiting())
                });
                let Ok((true, pending)) = result else { break };
                search_pending = pending;
                hurry = started.elapsed() >= SSH_DRAIN_BUDGET;
                // A full queue wakes synchronously. A short timer leaves the native
                // event loop idle long enough to dispatch input and paint messages.
                busy += started.elapsed();
                if ready.is_some() && busy >= SSH_DRAIN_BUDGET {
                    // WinRT thread-pool timers can round a 1ms request up to a
                    // clock tick. Rust's Windows sleep uses a waitable timer.
                    #[cfg(windows)]
                    cx.background_executor()
                        .spawn(async { std::thread::sleep(Duration::from_millis(1)) })
                        .await;
                    #[cfg(not(windows))]
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                    busy = Duration::ZERO;
                }
            }
        }));
    }

    /// Applies events the caller already took from the source.
    ///
    /// The window drains the attempt's event channel before this pane exists, and a
    /// batch where the connection notice and the first output arrived together is
    /// the common case; the output cannot be given back to the channel, so it is
    /// handed over here and applied in the order it arrived. Dropping it would open
    /// the remote terminal with the first screen missing.
    /// Returns whether the batch belonged to this pane: a batch drained under another
    /// session or another process of this session is dropped, because applying it
    /// would put one session's output into another one's screen.
    pub fn adopt_events(
        &mut self,
        tag: EventTag,
        events: Vec<SourceEvent>,
        cx: &mut Context<Self>,
    ) -> bool {
        if tag != self.tag {
            return false;
        }
        if events.is_empty() {
            return true;
        }
        for event in coalesce_output(events) {
            self.handle_event(event, cx);
        }
        // The batch is applied; its output is counted on the same schedule as the
        // poll loop's, and a session that ended here is counted at once.
        let ended = !self.state.accepts_input();
        if self.settle_output_search(ended, cx) {
            self.schedule_search_flush(cx);
        }
        cx.notify();
        true
    }

    /// Counts the output that arrived while the bar was open, if it is time to.
    ///
    /// `force` counts at once: the session ended, the screen switched or the stream
    /// went quiet, and a deferred count would leave the final output uncounted. Returns
    /// whether output is still waiting to be counted.
    fn settle_output_search(&mut self, force: bool, cx: &mut Context<Self>) -> bool {
        if !self.output_search_pending {
            return false;
        }
        if !self.search_open {
            self.output_search_pending = false;
            return false;
        }
        let now = cx.background_executor().now();
        let due = self
            .output_search_at
            .is_none_or(|at| now.saturating_duration_since(at) >= OUTPUT_SEARCH_INTERVAL);
        if !(force || due) {
            return true;
        }
        self.refresh_search(false);
        self.output_search_at = Some(now);
        cx.notify();
        self.output_search_pending
    }

    /// Counts the waiting output once the interval has passed, for output that arrived
    /// outside the poll loop: that loop may be asleep on the source's wakeup.
    fn schedule_search_flush(&mut self, cx: &mut Context<Self>) {
        if self.search_flush.is_some() || !self.output_search_pending {
            return;
        }
        let now = cx.background_executor().now();
        let wait = self.output_search_at.map_or(Duration::ZERO, |at| {
            OUTPUT_SEARCH_INTERVAL.saturating_sub(now.saturating_duration_since(at))
        });
        let timer = cx.background_executor().timer(wait);
        self.search_flush = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.search_flush = None;
                // Still waiting means the screen is the full-screen program's, whose
                // grid is not searched; the switch back counts it.
                pane.settle_output_search(true, cx);
            });
        }));
    }

    /// Applies every event that arrived since the last poll.
    ///
    /// Returns whether polling should continue: a pane whose process ended stops
    /// polling instead of waking up for ever.
    fn drain_events(&mut self, cx: &mut Context<Self>) -> bool {
        // Capacity in the input queue often returns while output is still arriving;
        // every drain is therefore also a retry point for answers held whole.
        self.flush_protocol_writes(cx);
        self.flush_automation(cx);
        let locale = self.locale;
        let Some(source) = self.source.as_mut() else {
            return false;
        };
        let ssh = matches!(
            source,
            PaneSource::Remote(_)
                | PaneSource::Chain(_)
                | PaneSource::SharedShell(_)
                | PaneSource::Telnet(_)
        );
        // A source that wakes its reader drains until it is empty (within the budget):
        // the wakeup that brought this drain may stand for more than one batch.
        let drains_all = ssh || matches!(source, PaneSource::Local(_));
        let deadline = std::time::Instant::now() + SSH_DRAIN_BUDGET;
        let mut events = source.drain(locale);
        // What the line itself reported - a refused send, a frame the driver cut short,
        // bytes it dropped, or an async break failure - is taken even when no state event
        // came with it: it is news about the device, and the pane is where a person reads it.
        let line = match self.source.as_mut() {
            Some(PaneSource::Serial(link)) => {
                let mut said = None;
                for (note, tone) in [
                    link.take_send_problem().map(|note| (note, Tone::Warning)),
                    link.take_incomplete().map(|note| (note, Tone::Warning)),
                    link.take_loss().map(|note| (note, Tone::Warning)),
                    link.take_break_problem().map(|note| (note, Tone::Danger)),
                ]
                .into_iter()
                .flatten()
                {
                    said = Some((note, tone));
                }
                said
            }
            _ => None,
        };
        if let (Some((note, tone)), Some(serial)) = (line, self.serial.as_mut()) {
            serial.say_with_tone(note, tone);
            cx.notify();
        }
        if self.state.accepts_input()
            && self.serial.as_ref().is_some_and(|serial| {
                serial.modem_status_supported()
                    && serial
                        .modem_polled_at()
                        .is_none_or(|at| at.elapsed() >= SERIAL_MODEM_POLL_INTERVAL)
            })
            && self.poll_serial_modem_status()
        {
            cx.notify();
        }
        let was_alternate = self.alternate_screen();
        let mut live = self.state.accepts_input();
        let changed = !events.is_empty();
        // Coalesce plain log traffic. Applications that repaint the screen or
        // change rendition keep their normal display cadence.
        let mut streaming_text = ssh && !was_alternate;
        let mut output_bytes = 0;
        while !events.is_empty() {
            for event in coalesce_output(events) {
                if let SourceEvent::Data(bytes) = event {
                    if streaming_text && bytes.contains(&0x1b) {
                        streaming_text = false;
                    }
                    // A transfer's bytes never reach the parser or the log; what is
                    // left is the terminal's (R8).
                    let bytes = self.inband_output(&bytes, cx);
                    if bytes.is_empty() {
                        continue;
                    }
                    output_bytes += bytes.len();
                    self.wake_cursor(cx);
                    self.record_output(&bytes);
                    let effects = self.core.feed(&bytes);
                    if !bytes.is_empty()
                        && !self.alternate_screen()
                        && self.core.display_offset() > 0
                    {
                        self.unseen_output = true;
                    }
                    self.apply_effects(effects, cx);
                    self.watch_output(&bytes, cx);
                    self.output_search_pending = self.search_open;
                    live = self.state.accepts_input();
                } else {
                    streaming_text = false;
                    live = self.handle_event(event, cx);
                }
            }
            if !drains_all || !live || std::time::Instant::now() >= deadline {
                break;
            }
            let Some(source) = self.source.as_mut() else {
                break;
            };
            events = source.drain(locale);
        }
        // A continuous log stream must not rescan all scrollback every 12 ms.
        // User edits/navigation still refresh immediately. Flush the pending scan
        // on a quiet poll or exit too, so the final output is never left stale.
        self.settle_output_search(
            !changed || !live || self.alternate_screen() != was_alternate,
            cx,
        );
        if changed {
            if streaming_text && !self.alternate_screen() {
                self.repaint_ssh_output(output_bytes, cx);
            } else {
                cx.notify();
            }
        }
        live
    }

    /// Echo and other small replies repaint immediately. During a flood, draw at
    /// most once per interval and flush the final update even if no more data arrives.
    fn repaint_ssh_output(&mut self, bytes: usize, cx: &mut Context<Self>) {
        const FRAME_INTERVAL: Duration = Duration::from_millis(32);
        const BURST_BYTES: usize = 4096;
        if self.output_repaint.pending {
            return;
        }
        let now = cx.background_executor().now();
        let remaining = self
            .output_repaint
            .deadline
            .map_or(Duration::ZERO, |deadline| {
                deadline.saturating_duration_since(now)
            });
        if remaining.is_zero() {
            self.output_repaint.deadline = Some(now + FRAME_INTERVAL);
            self.output_repaint.bytes = bytes;
            cx.notify();
            return;
        }
        self.output_repaint.bytes = self.output_repaint.bytes.saturating_add(bytes);
        if self.output_repaint.bytes < BURST_BYTES {
            cx.notify();
            return;
        }
        self.output_repaint.pending = true;
        let timer = cx.background_executor().timer(remaining);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.output_repaint.pending = false;
                pane.output_repaint.deadline =
                    Some(cx.background_executor().now() + FRAME_INTERVAL);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_event(&mut self, event: SourceEvent, cx: &mut Context<Self>) -> bool {
        match event {
            SourceEvent::Data(bytes) => {
                let bytes = self.inband_output(&bytes, cx);
                self.feed_output(&bytes, cx);
                self.state.accepts_input()
            }
            SourceEvent::Exited(report) => {
                self.discard_protocol_writes();
                // A paste still waiting for its answer can never be written now:
                // confirming it would send bytes to a process that is gone, so the
                // question ends with the session that asked it (R7).
                self.set_pending_paste(None);
                self.line_sender = None;
                self.state = PaneState::Exited { report };
                self.automation_session_ended();
                self.inband_session_ended(shellune_core::TransferFailure::RemoteAborted, cx);
                false
            }
            SourceEvent::Lost(reason) => {
                // The session did start; what failed is reading it. Saying it "could
                // not be started" would send the user to fix a launch that worked, so
                // the pane states the loss as a loss (R17).
                let failure = self.origin.lost_failure(reason);
                self.end_as_lost(failure, cx);
                false
            }
            SourceEvent::X11(status) => {
                // A display that failed does not end the session: the shell keeps
                // working and the status is news for the session bar (R11).
                self.x11 = Some(status);
                self.state.accepts_input()
            }
            SourceEvent::AgentForward(status) => {
                // A refused or unavailable agent bridge does not end the session:
                // the shell keeps working and the status is shown on the session bar (R1).
                self.agent_forward = Some(status);
                self.state.accepts_input()
            }
            SourceEvent::Platform(platform) => {
                cx.emit(PaneRequest::Platform(platform));
                self.state.accepts_input()
            }
        }
    }

    /// Ends a session that was live, the way a lost source does: what was waiting to be
    /// written is dropped, the waiting paste ends with it for the same reason as at an
    /// exit, and the pane states the loss.
    fn end_as_lost(&mut self, failure: SessionFailure, cx: &mut Context<Self>) {
        self.discard_protocol_writes();
        self.set_pending_paste(None);
        self.line_sender = None;
        self.state = PaneState::Lost(failure);
        self.automation_session_ended();
        self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
    }

    /// Ends a capture session through the same step a lost source takes (R4), with the
    /// reason the fixture states, so the pane draws what a disconnected terminal draws.
    /// No transport exists behind it to be told.
    #[cfg(feature = "ui-capture")]
    pub fn capture_end(&mut self, failure: SessionFailure, cx: &mut Context<Self>) {
        self.end_as_lost(failure, cx);
        cx.notify();
    }

    /// Shows output the transfer detection let through: the log, the grid, the
    /// output watchers and the find bar's count see the same bytes.
    fn feed_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.wake_cursor(cx);
        let was_alternate = self.alternate_screen();
        self.record_output(bytes);
        let effects = self.core.feed(bytes);
        if !self.alternate_screen() && self.core.display_offset() > 0 {
            self.unseen_output = true;
        }
        self.apply_effects(effects, cx);
        self.watch_output(bytes, cx);
        // Counted on the coalesced schedule, like the poll loop's output: a
        // batch of many chunks must not rescan the scrollback once per chunk.
        self.output_search_pending |= self.search_open;
        if self.alternate_screen() != was_alternate {
            self.settle_output_search(true, cx);
        }
    }

    fn apply_effects(&mut self, effects: TerminalEffects, cx: &mut Context<Self>) {
        // A failed log write is noticed with the next output, which is when it
        // happened; the terminal itself carries on (R3).
        self.check_log(cx);
        // Read the background flags before the clipboard text is moved out: the notice
        // is two booleans and never anything the terminal printed (R7).
        let notices = TerminalAttention {
            bell: effects.bell,
            finished: effects.commands_finished > 0,
        };
        if !effects.writes.is_empty() {
            // A device-attribute query has to be answered or the program that asked
            // waits for ever. The batch is kept whole: the input budget either accepts
            // all of it or none of it, so a partial answer is never duplicated when
            // capacity returns.
            self.protocol_writes.push_back(effects.writes);
            self.flush_protocol_writes(cx);
        } else {
            // A quiet output batch is still a chance to retry an answer whose first
            // attempt found the input budget full.
            self.flush_protocol_writes(cx);
        }
        if let Some(text) = effects.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if !notices.is_empty() {
            // A bell byte and a command end the shell reported are remembered for the
            // window, which marks the tab only when it is not the one on screen (R7).
            self.attention.absorb(notices);
        }
        // A program's notification request and a long command's end are kept for the
        // window, which alone knows whether this terminal is in front (R2). Bounded, so
        // a window that is not collecting cannot make a pane grow without limit.
        for notice in effects.notices {
            self.push_system_notice(PaneNotice::Program(notice));
        }
        if let Some(finished) = effects.finished_command {
            self.push_system_notice(PaneNotice::Finished(finished));
        }
        self.progress
            .note_activity(self.core.block_generation(), effects.commands_finished);
        let had_hint = self.failure_hint;
        self.track_failure_hint(effects.commands_finished > 0);
        if self.failure_hint != had_hint {
            cx.notify();
        }
        if effects.commands_finished > 0 {
            self.record_finished_blocks_to_history(effects.commands_finished, cx);
        }
        self.refresh_path_completion(cx);
        if let Some(directory) = effects.directory {
            // The shell stated where it is. The report is kept until the window reads
            // it, so one that arrived between two frames is not lost; keeping only the
            // newest is right, because each report replaces the previous position of
            // the same shell (R15).
            self.directory = Some(directory);
        }
        if let Some(update) = effects.title {
            // Cleaned once here, so a title that only differs in hidden characters
            // or spacing changes nothing and the tab is not redrawn for it.
            let title = update
                .as_set()
                .and_then(program_title_in_limits)
                .filter(|title| !is_console_default_title(title));
            if title != self.program_title {
                self.program_title = title;
                self.title_changed = true;
            }
        }
    }

    /// The title the program running here gave its window, cleaned, if it gave one.
    pub fn program_title(&self) -> Option<&str> {
        self.program_title.as_deref()
    }

    /// Forgets the title the program gave its window, because its session ended.
    ///
    /// Reported as a change when there was one, so a window that still holds the
    /// title drops it too; dropping it twice changes nothing.
    pub fn forget_program_title(&mut self) {
        if self.program_title.take().is_some() {
            self.title_changed = true;
        }
    }

    /// Takes a change of [`Self::program_title`] since the last call: `Some(title)`
    /// when it changed (`Some(None)` when the program took it back), `None` when it
    /// did not.
    pub fn take_title_change(&mut self) -> Option<Option<String>> {
        std::mem::take(&mut self.title_changed).then(|| self.program_title.clone())
    }

    /// Takes the background notices this terminal produced since the last call.
    ///
    /// The window collects them, so the same bell is never marked twice. Reading them
    /// does not touch the grid, the blocks or the session state.
    pub fn take_attention(&mut self) -> TerminalAttention {
        std::mem::take(&mut self.attention)
    }

    /// Hands output to the running log, if there is one (R3). Called with every chunk
    /// the grid receives, before it is parsed, so the log is the same stream.
    fn record_output(&self, bytes: &[u8]) {
        if let Some(log) = &self.log {
            log.writer.write(bytes);
        }
    }

    /// Stops a log whose writing failed and tells the window why (R3). The terminal
    /// is not touched: the session goes on, only the file stops growing.
    fn check_log(&mut self, cx: &mut Context<Self>) {
        if self
            .log
            .as_mut()
            .is_some_and(|log| log.writer.poll_error().is_some())
            && let Some(report) = self.stop_log(cx)
        {
            cx.emit(PaneRequest::LogEnded(report));
        }
    }

    /// The endpoint of this process, independent of later address book edits.
    pub(super) fn connected_target(&self) -> String {
        match (&self.origin, &self.serial) {
            (PaneOrigin::Local(shell), _) => shell.program().to_owned(),
            (PaneOrigin::Serial { device }, Some(serial)) => {
                // Initial opens append a flow-control description after the
                // baud and frame. Saved records and in-place reopens omit it.
                let settings = serial.settings();
                let line = settings.split_once(',').map_or(settings, |(line, _)| line);
                format!("{device}@{line}")
            }
            _ => self.origin.label().to_owned(),
        }
    }

    /// During an in-place port switch the old pane is still visible without a link.
    pub(super) fn can_start_log(&self) -> bool {
        self.state.accepts_input()
            && self.log.is_none()
            && (self.serial.is_none() || self.source.is_some())
    }

    /// Starts a new output log without replacing any file or active writer.
    ///
    /// # Errors
    ///
    /// Returns why the file could not be created; nothing is started then.
    pub fn start_log(
        &mut self,
        path: &std::path::Path,
        format: LogFormat,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.log.is_some() {
            return Err(crate::app::copy::session_logs_for(self.locale)
                .already
                .to_owned());
        }
        // The secrets the login script sent are masked in every log of this session,
        // including one started after they were sent (R3).
        let mask = self.automation.model.mask().clone();
        let log =
            SessionLog::start_masked(path, format, mask).map_err(|error| error.to_string())?;
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |pane, cx| {
                        pane.check_log(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self.log = Some(ActiveLog {
            writer: log,
            started: std::time::Instant::now(),
            _tick: tick,
        });
        cx.notify();
        Ok(())
    }

    /// Stops the running log, writing what it was given (R3).
    ///
    /// A terminal without a log is left untouched: the window asks every terminal of
    /// an ending session, and a redraw requested here would make it ask again.
    pub fn stop_log(&mut self, cx: &mut Context<Self>) -> Option<LogReport> {
        let report = self.log.take()?.writer.stop();
        cx.notify();
        Some(report)
    }

    /// The file this terminal is logging to and how, while it is (R3).
    #[must_use]
    pub fn logging(&self) -> Option<(&std::path::Path, LogFormat)> {
        self.log
            .as_ref()
            .map(|log| (log.writer.path(), log.writer.format()))
    }

    /// The name a new log of this terminal is offered under (R3):
    /// `<source>-YYYYMMDD-HHMMSSZ.log`, the time in UTC and the source label
    /// reduced to characters every file system takes.
    #[must_use]
    pub fn default_log_name(&self, now_unix: u64) -> String {
        default_log_name(self.origin.label(), now_unix)
    }

    // -----------------------------------------------------------------------
    // Login script and triggers (R3)
    // -----------------------------------------------------------------------

    /// Gives the pane its login script (not started yet) and its triggers, global
    /// ones first. Output is watched from now on, so a prompt that arrives before the
    /// script starts is still answered when it does.
    pub fn install_automation(
        &mut self,
        steps: Vec<shellune_core::LoginStep>,
        triggers: &[shellune_core::Trigger],
        cx: &mut Context<Self>,
    ) {
        self.automation.model.mark_installed();
        self.automation.model.arm_script(steps);
        self.set_triggers(triggers, cx);
    }

    /// Gives the pane its login script again, not started yet, after its session was
    /// reopened in place: what the earlier run left above the grid goes away (R3).
    pub fn rearm_login_script(
        &mut self,
        steps: Vec<shellune_core::LoginStep>,
        cx: &mut Context<Self>,
    ) {
        self.automation.timer = None;
        self.automation.outbox.clear();
        self.automation.model.arm_script(steps);
        cx.notify();
    }

    /// Whether the window already gave this pane its script and triggers.
    #[must_use]
    pub fn automation_installed(&self) -> bool {
        self.automation.model.installed()
    }

    /// Replaces the triggers watched; the highlights among them are painted at once.
    pub fn set_triggers(&mut self, triggers: &[shellune_core::Trigger], cx: &mut Context<Self>) {
        let highlights = self.automation.model.set_triggers(triggers);
        self.core.set_user_highlights(highlights);
        cx.notify();
    }

    /// Whether an installed login script has not started yet.
    #[must_use]
    pub fn login_script_armed(&self) -> bool {
        self.automation.model.script_armed()
    }

    /// The vault credentials the installed login script reads.
    #[must_use]
    pub fn login_script_credentials(&self) -> Vec<shellune_core::CredentialId> {
        self.automation.model.script_credentials()
    }

    /// The script waits for the vault the window is unlocking.
    pub fn wait_login_script_for_vault(&mut self, cx: &mut Context<Self>) {
        self.automation.model.wait_for_vault();
        cx.notify();
    }

    /// Starts the installed login script.
    pub fn start_login_script(&mut self, cx: &mut Context<Self>) {
        if !self.state.accepts_input() {
            self.automation.model.session_ended();
            cx.notify();
            return;
        }
        let now = cx.background_executor().now();
        let effects = self.automation.model.start_script(now);
        self.run_automation(effects, cx);
    }

    /// The login script does not run: the session goes on without it.
    pub fn skip_login_script(
        &mut self,
        why: crate::app::automation::ScriptSkip,
        cx: &mut Context<Self>,
    ) {
        self.automation.model.skip_script(why);
        self.automation.timer = None;
        cx.notify();
    }

    /// Stops the login script: nothing more is sent for it.
    pub fn cancel_login_script(&mut self, cx: &mut Context<Self>) {
        self.automation.model.cancel_script();
        self.automation.timer = None;
        self.drop_script_writes();
        cx.notify();
    }

    /// Hides the login script's line; a script still running is cancelled.
    pub fn dismiss_login_script(&mut self, cx: &mut Context<Self>) {
        let active = self
            .automation
            .model
            .script_status()
            .is_some_and(|status| status.is_active());
        if active {
            self.cancel_login_script(cx);
        }
        self.automation.model.dismiss_script();
        cx.notify();
    }

    /// The window's answer to [`PaneRequest::LoginSecret`]: the password, read from the
    /// vault now, or `None` when the vault could not give it.
    pub fn deliver_login_secret(
        &mut self,
        step: usize,
        secret: Option<shellune_core::SecretString>,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        let effects = self.automation.model.secret_arrived(step, secret, now);
        self.run_automation(effects, cx);
    }

    /// Where the login script is, shown or dismissed, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn login_script_status_for_test(&self) -> Option<crate::app::automation::ScriptStatus> {
        self.automation.model.script_status_for_test()
    }

    /// The secrets this session's logs mask, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn masked_secrets_for_test(&self) -> usize {
        self.automation.model.mask().len()
    }

    /// The ink of the cells showing `needle` on the first visible row that holds it
    /// (ASCII text only), for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn foreground_of_for_test(&self, needle: &str) -> Option<Vec<shellune_terminal::Rgb>> {
        let snapshot = self.core.snapshot();
        snapshot.rows.iter().find_map(|row| {
            // Where each cell's text starts in the row's text.
            let mut text = String::new();
            let mut starts = Vec::new();
            for (index, cell) in row.cells.iter().enumerate() {
                for _ in cell.text.as_str().bytes() {
                    starts.push(index);
                }
                text.push_str(cell.text.as_str());
            }
            let at = text.find(needle)?;
            let cells: std::collections::BTreeSet<usize> =
                starts[at..at + needle.len()].iter().copied().collect();
            Some(
                cells
                    .into_iter()
                    .map(|index| row.cells[index].foreground)
                    .collect(),
            )
        })
    }

    /// Reads one chunk of device output for the script and the triggers.
    fn watch_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        // Output means the prompt is not settled yet: the bootstrap waits for quiet.
        self.schedule_remote_bootstrap(cx);
        let alternate = self.alternate_screen();
        let now = cx.background_executor().now();
        let effects = self.automation.model.output(bytes, alternate, now);
        if !effects.is_empty() {
            self.run_automation(effects, cx);
        }
    }

    /// The session ended: the script stops where it was and nothing more is written.
    fn automation_session_ended(&mut self) {
        self.automation.model.session_ended();
        self.automation.timer = None;
        self.automation.outbox.clear();
        self.automation.retry = None;
    }

    /// Drops every answer still waiting to be written: the script's and, with them,
    /// any trigger answer queued behind them.
    fn drop_script_writes(&mut self) {
        // The queue does not say whose an answer is, and nothing of a cancelled
        // script - its typed text or a password - may follow the cancel. A trigger
        // whose answer is dropped answers again at the next matching line.
        self.automation.outbox.clear();
    }

    /// Carries out what the automation asked for.
    fn run_automation(
        &mut self,
        effects: Vec<crate::app::automation::Effect>,
        cx: &mut Context<Self>,
    ) {
        use crate::app::automation::Effect;
        for effect in effects {
            match effect {
                Effect::Write { text, secret } => {
                    self.automation.outbox.push_back((text, secret));
                }
                Effect::NeedSecret { step, credential } => {
                    cx.emit(PaneRequest::LoginSecret { step, credential });
                }
                Effect::Timer { generation, after } => {
                    let timer = cx.background_executor().timer(after);
                    self.automation.timer = Some(cx.spawn(async move |this, cx| {
                        timer.await;
                        let _ = this.update(cx, |pane, cx| {
                            pane.automation.model.timer_fired(generation);
                            cx.notify();
                        });
                    }));
                }
                Effect::Notify { name, line } => {
                    self.push_system_notice(PaneNotice::Trigger { name, line });
                }
                Effect::Fired(ids) => cx.emit(PaneRequest::TriggersFired(ids)),
            }
        }
        self.flush_automation(cx);
        cx.notify();
    }

    /// Writes the script's and the triggers' answers the session can take now, in
    /// order; the rest waits for the next output or a short retry.
    fn flush_automation(&mut self, cx: &mut Context<Self>) {
        while let Some((text, secret)) = self.automation.outbox.pop_front() {
            if !self.state.accepts_input() {
                self.automation.outbox.clear();
                return;
            }
            if !self.write_automation(&text, secret, cx) {
                self.automation.outbox.push_front((text, secret));
                self.schedule_automation_retry(cx);
                return;
            }
        }
    }

    fn schedule_automation_retry(&mut self, cx: &mut Context<Self>) {
        if self.automation.retry.is_some() {
            return;
        }
        let timer = cx.background_executor().timer(OUTPUT_POLL_INTERVAL);
        self.automation.retry = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.automation.retry = None;
                pane.flush_automation(cx);
            });
        }));
    }

    /// Writes one answer of the script or a trigger, behind any protocol answer.
    ///
    /// It is the session's input, but not the user's: it is not shared with a
    /// broadcast group and does not move the view. A password is never echoed
    /// locally on a serial line and never taken for a typed command (R3).
    fn write_automation(
        &mut self,
        text: &shellune_core::SecretString,
        secret: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.flush_protocol_writes(cx);
        if self.protocol_input_barrier() {
            return false;
        }
        let bytes = text.expose().as_bytes();
        let Some(serial) = self.serial.as_ref() else {
            let accepted = self.write(bytes, cx);
            if accepted {
                self.record_accepted_input(bytes);
                if !secret {
                    self.core.note_command_input(bytes);
                }
            }
            return accepted;
        };
        let format = serial.format();
        let echo = serial.echo() && !secret;
        let mut outgoing = format.apply(bytes);
        if outgoing.is_empty() {
            return true;
        }
        let accepted = self.write(&outgoing, cx);
        if accepted {
            self.record_accepted_input(bytes);
        }
        if accepted && echo {
            self.echo(&format.echo(&outgoing), cx);
        }
        outgoing.fill(0);
        accepted
    }

    /// The line above the grid that says where the login script is, with its Cancel
    /// or Dismiss button.
    fn login_strip(&self, metrics: Metrics, cx: &mut Context<Self>) -> Option<gpui::Div> {
        use crate::app::automation::{ScriptFailure, ScriptSkip, ScriptStatus};
        let status = self.automation.model.script_status()?;
        let strings = crate::app::copy::automation_for(self.locale);
        let fill = crate::app::copy::fill;
        let (text, tone, active) = match &status {
            ScriptStatus::WaitingForVault { .. } => {
                (strings.script_waiting_vault.to_owned(), Tone::Neutral, true)
            }
            ScriptStatus::Running {
                step,
                total,
                expect,
            } => (
                fill(
                    strings.script_running,
                    &[
                        ("step", &step.to_string()),
                        ("total", &total.to_string()),
                        ("expect", expect),
                    ],
                ),
                Tone::Neutral,
                true,
            ),
            ScriptStatus::Failed { step, reason, .. } => {
                let reason = match reason {
                    ScriptFailure::TimedOut { secs } => {
                        fill(strings.script_timed_out, &[("secs", &secs.to_string())])
                    }
                    ScriptFailure::SessionEnded => strings.script_session_ended.to_owned(),
                    ScriptFailure::SecretUnavailable => {
                        strings.script_secret_unavailable.to_owned()
                    }
                    ScriptFailure::BadPattern => strings.script_bad_pattern.to_owned(),
                };
                (
                    fill(
                        strings.script_failed,
                        &[("step", &step.to_string()), ("reason", &reason)],
                    ),
                    Tone::Danger,
                    false,
                )
            }
            ScriptStatus::Skipped(ScriptSkip::VaultLocked) => (
                strings.script_skipped_vault.to_owned(),
                Tone::Warning,
                false,
            ),
            // A script that is done or was cancelled has nothing left to say.
            ScriptStatus::Finished { .. } | ScriptStatus::Cancelled => return None,
        };
        let button = if active {
            strings.script_cancel
        } else {
            strings.script_dismiss
        };
        let selector = if active {
            "terminal.login.cancel"
        } else {
            "terminal.login.dismiss"
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::HALF))
                .bg(theme::swatch(shell_palette::CHROME))
                .border_b_1()
                .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.8))
                .text_size(metrics.caption_size())
                .debug_selector(|| "terminal.login".to_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .flex_1()
                        .min_w_0()
                        .when(active, |row| {
                            row.child(components::loading_indicator(metrics))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(match tone {
                                    Tone::Danger | Tone::Warning => tone.text(),
                                    _ => theme::swatch(shell_palette::TEXT_SECONDARY),
                                })
                                .debug_selector(|| "terminal.login.text".to_owned())
                                .child(SharedString::from(text)),
                        ),
                )
                .child(
                    components::compact_button(button, components::Variant::Ghost, metrics)
                        .id(selector)
                        .debug_selector(move || selector.to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if active {
                                this.cancel_login_script(cx);
                            } else {
                                this.dismiss_login_script(cx);
                            }
                        })),
                ),
        )
    }

    /// Whether the login script's line is above the grid: `Some(true)` while the
    /// script can be cancelled, `Some(false)` while its line can be dismissed.
    #[must_use]
    pub fn login_strip_state(&self) -> Option<bool> {
        let status = self.automation.model.script_status()?;
        match status {
            crate::app::automation::ScriptStatus::Finished { .. }
            | crate::app::automation::ScriptStatus::Cancelled => None,
            status => Some(status.is_active()),
        }
    }

    /// Cancels the running login script, or hides the line of one that stopped - the
    /// strip's own button, for the command palette (R3).
    pub fn end_login_script(&mut self, cx: &mut Context<Self>) {
        match self.login_strip_state() {
            Some(true) => self.cancel_login_script(cx),
            Some(false) => self.dismiss_login_script(cx),
            None => {}
        }
    }

    /// Whether the login script's line is shown, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn login_strip_shown_for_test(&self) -> bool {
        self.login_strip_state().is_some()
    }

    /// Keeps one notification for the window, dropping the oldest past a small bound.
    fn push_system_notice(&mut self, notice: PaneNotice) {
        const MOST: usize = 16;
        if self.system_notices.len() >= MOST {
            self.system_notices.remove(0);
        }
        self.system_notices.push(notice);
    }

    /// Takes the desktop notifications this terminal produced since the last call
    /// (R2). The window decides about each one.
    pub fn take_system_notices(&mut self) -> Vec<PaneNotice> {
        std::mem::take(&mut self.system_notices)
    }

    /// Takes what X11 forwarding reported since the last call (R11).
    ///
    /// The window keeps it beside the session, because the session bar is where a
    /// remote program's access to this machine's display is stated. Reading it does
    /// not touch the grid or the session state.
    pub fn take_x11_status(&mut self) -> Option<X11Status> {
        self.x11.take()
    }

    /// Takes what SSH agent forwarding reported since the last call (R1).
    pub fn take_agent_forward_status(&mut self) -> Option<AgentForwardStatus> {
        self.agent_forward.take()
    }

    /// Takes the working directory the shell last reported with OSC 7 (R15).
    ///
    /// Reading it does not touch the grid, the blocks or the session state, and a
    /// shell that never reported one leaves this `None` rather than the directory a
    /// login usually starts in.
    pub fn take_directory_report(&mut self) -> Option<String> {
        self.directory.take()
    }

    /// Drops protocol answers whose session has ended, together with their retry.
    ///
    /// Dropping the task cancels the wake-up rather than leaving a timer whose only
    /// effect would be to inspect a queue for a dead source.
    fn discard_protocol_writes(&mut self) {
        self.protocol_writes.clear();
        self.protocol_retry = None;
    }

    /// Writes every pending protocol answer that the session can now take.
    ///
    /// Each queued batch is either accepted whole or left whole. The front batch is
    /// retried first on every output poll and on a short timer, because input capacity
    /// can return without the program printing anything; later batches never pass it.
    fn flush_protocol_writes(&mut self, cx: &mut Context<Self>) {
        while let Some(bytes) = self.protocol_writes.front().cloned() {
            if !self.write(&bytes, cx) {
                break;
            }
            let _ = self.protocol_writes.pop_front();
        }
        if !self.protocol_writes.is_empty() && self.state.accepts_input() {
            self.schedule_protocol_retry(cx);
        }
    }

    /// Retries protocol answers even when the program produces no more output.
    fn schedule_protocol_retry(&mut self, cx: &mut Context<Self>) {
        if self.protocol_retry.is_some() {
            return;
        }
        let timer = cx.background_executor().timer(OUTPUT_POLL_INTERVAL);
        self.protocol_retry = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.protocol_retry = None;
                pane.flush_protocol_writes(cx);
            });
        }));
    }

    /// Whether user input must not be sent because protocol answers are still ahead,
    /// or because a file transfer owns the stream (R8).
    fn protocol_input_barrier(&self) -> bool {
        !self.protocol_writes.is_empty() || self.inband.is_active()
    }

    /// Sends bytes the user produced, or refuses them while older protocol answers
    /// are still waiting.
    ///
    /// Refusing is deliberate rather than reordering: typing during a saturated input
    /// queue cannot be allowed to overtake a terminal response the program is waiting
    /// for. Normal typing is unaffected; only input produced while the input budget is
    /// already full is refused.
    ///
    /// Two rules of a serial session live here too, and both are about the user half
    /// of the line only (R21): the chosen line ending is written for every break, and
    /// local echo shows what was sent because a device that does not echo would
    /// otherwise leave the user typing blind. What the device returns takes `write`
    /// straight into the grid instead, so the transcript cannot gain a break the wire
    /// never carried.
    fn write_user(&mut self, bytes: &[u8], cx: &mut Context<Self>) -> bool {
        self.flush_protocol_writes(cx);
        if self.protocol_input_barrier() {
            return false;
        }
        let Some(serial) = self.serial.as_ref() else {
            let accepted = self.write(bytes, cx);
            if accepted {
                self.record_accepted_input(bytes);
                self.core.note_command_input(bytes);
            }
            return accepted;
        };
        let format = serial.format();
        let echo = serial.echo();
        let outgoing = format.apply(bytes);
        if !self.state.accepts_input() || outgoing.is_empty() {
            return false;
        }
        let accepted = self.write(&outgoing, cx);
        if accepted {
            self.record_accepted_input(bytes);
        }
        if accepted && echo {
            self.echo(&format.echo(&outgoing), cx);
        }
        accepted
    }

    /// Sends a terminal control report produced by the user (mouse or alternate
    /// scroll) without letting it pass a waiting protocol answer.
    fn write_control_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.flush_protocol_writes(cx);
        if !self.protocol_input_barrier() {
            let _ = self.write(bytes, cx);
        }
    }

    /// Shows a copy of what was just sent, as the local echo.
    ///
    /// The bytes go into the same grid the device writes into, because that is what a
    /// user reads; what keeps them from being mistaken for device output is that this is
    /// the only path that draws them, and it is called from the send path alone.
    fn echo(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        let was_alternate = self.alternate_screen();
        // The local echo is part of what the terminal shows, so it is part of the
        // log too; keys that were not echoed never are (R3).
        self.record_output(bytes);
        let effects = self.core.feed(bytes);
        self.apply_effects(effects, cx);
        self.output_search_pending |= self.search_open;
        let switched = self.alternate_screen() != was_alternate;
        if self.settle_output_search(switched, cx) {
            self.schedule_search_flush(cx);
        }
        cx.notify();
    }

    fn write(&mut self, bytes: &[u8], cx: &mut Context<Self>) -> bool {
        if bytes.is_empty() || !self.state.accepts_input() {
            return false;
        }
        #[cfg(test)]
        if self.reject_writes > 0 {
            self.reject_writes -= 1;
            return false;
        }
        let locale = self.locale;
        let accepted = {
            let Some(source) = self.source.as_mut() else {
                #[cfg(test)]
                self.sent.extend_from_slice(bytes);
                return true;
            };
            match source.write(bytes, locale) {
                Ok(accepted) => {
                    if !matches!(source, PaneSource::Serial(_)) && self.input_busy == accepted {
                        self.input_busy = !accepted;
                        cx.notify();
                    }
                    accepted
                }
                Err(error) => {
                    // A write that fails happened on a session that was live: the program ran
                    // and the channel is gone, which is a loss and not a launch failure.
                    let failure = self.origin.lost_failure(error);
                    self.line_sender = None;
                    self.state = PaneState::Lost(failure);
                    self.discard_protocol_writes();
                    self.automation_session_ended();
                    self.inband_session_ended(shellune_core::TransferFailure::ConnectionLost, cx);
                    cx.notify();
                    return false;
                }
            }
        };
        if accepted {
            // Only a test keeps a copy of the byte stream; a release build would grow
            // it for the life of the session. It records bytes only after the session
            // accepted them, so a budget refusal is not mistaken for delivery.
            #[cfg(test)]
            self.sent.extend_from_slice(bytes);
        }
        accepted
    }

    fn reveal_input(&mut self, cx: &mut Context<Self>) {
        self.core.scroll_to_bottom();
        self.scroll_fraction = 0.0;
        self.scroll_fraction_x = 0.0;
        self.scroll_gesture_pinned = self.scroll_gesture_active;
        self.unseen_output = false;
        cx.notify();
    }

    /// Clears both the visible primary screen and its scrollback history.
    pub fn clear_terminal_and_scrollback(&mut self, cx: &mut Context<Self>) {
        if self.alternate_screen() {
            return;
        }
        self.core.clear_screen_and_scrollback();
        self.scroll_fraction = 0.0;
        self.scroll_fraction_x = 0.0;
        self.scroll_gesture_pinned = false;
        self.unseen_output = false;
        self.hovered_link = None;
        self.menu_link = None;
        if self.search_open {
            self.search_scroll = None;
            // The user emptied the history; nothing was dropped behind their back.
            self.search_mark = None;
            self.refresh_search(false);
        }
        cx.notify();
    }

    /// User input reveals the live cursor. Protocol replies and mouse reports
    /// use `write` directly so they cannot disturb someone reading history.
    fn write_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) -> bool {
        if bytes.is_empty() || !self.state.accepts_input() {
            return false;
        }
        // Anything typed while the SSH integration line waits for its prompt means
        // the user has the line now: typing over it could run half their input
        // (R1).
        self.skip_remote_bootstrap(cx);
        self.wake_cursor(cx);
        self.reveal_input(cx);
        self.write_user(bytes, cx)
    }

    /// Sends what a key press means, or scrolls for the view-only combinations.
    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.wake_cursor(cx);
        // An open menu owns the keyboard (ADR-5): the arrows walk its cursor,
        // Home/End jump, Enter or Space activate the row once, Escape closes the
        // menu, and nothing - not even an unhandled key - is written to the shell
        // behind it. A repeat of a held Enter or Space does not activate again;
        // the arrows are free to repeat.
        if self.menu.is_some() || self.more_menu.is_some() {
            self.menu_key(event, window, cx);
            cx.stop_propagation();
            return;
        }
        // The inline command card owns the keyboard while it is open (R3): a key
        // that reached the grid anyway goes back to the card's field, and nothing
        // is written to the shell behind it.
        if self.inline_ai_open() {
            self.inline_ai_grid_key(event, window, cx);
            cx.stop_propagation();
            return;
        }
        let keystroke = &event.keystroke;
        // The physical menu key and Shift+F10 open the right-click menu at the cursor
        // row - but only further down, once every floating owner has had its say:
        // an open menu answers above, and the blocks panel and the find bar consume
        // every key while they hold the keyboard, so the menu key can never stack a
        // second layer over them (ADR-5).
        let menu_key_pressed = is_menu_key(keystroke);
        // The command blocks panel, while it holds the keyboard, consumes every key:
        // Escape steps back towards the grid one layer at a time and nothing else
        // may leak to the shell (ADR-6).
        if self.blocks_focused {
            self.blocks_key(event, window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let modifiers = KeyModifiers {
            shift: keystroke.modifiers.shift,
            control: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            platform: keystroke.modifiers.platform,
        };
        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
        // A terminal whose session is over takes no keys of its own, so Tab moves on to
        // the banner above it and its commands are reached without the pointer (ADR-6).
        if keystroke.key == "tab"
            && plain
            && !modifiers.shift
            && !self.state.accepts_input()
            && !self.search_captures_keyboard()
            && let Some(focus) = self.banner_focus.borrow().clone()
        {
            window.focus(&focus);
            cx.stop_propagation();
            return;
        }

        // Enter in a terminal whose session is over starts it again, the banner's own
        // "Reconnect" without the pointer. The window decides whether another attempt
        // can help; a held key asks once.
        if keystroke.key == "enter"
            && plain
            && !modifiers.shift
            && !event.is_held
            && !self.state.accepts_input()
            && self.serial.is_none()
            && !self.search_captures_keyboard()
        {
            // The other members of a broadcast group are not over: the Enter that
            // finishes a command typed into all of them still reaches them (R1).
            self.offer_broadcast(BroadcastInput::Key(keystroke.clone()), cx);
            cx.emit(PaneRequest::Reconnect);
            cx.stop_propagation();
            return;
        }

        // A file transfer owns the stream (R8): Escape or Ctrl+C stops it, Enter takes
        // the offered save location, and no other key reaches the remote program.
        if self.inband_key(event, cx) {
            cx.stop_propagation();
            return;
        }

        // While the find bar holds the keyboard, every editing, navigation and control
        // key belongs to the query rather than the shell (R3): Escape closes the bar and
        // hands the terminal back, Enter/Shift+Enter step through hits, Alt+C/Alt+R toggle
        // switches, arrow/Home/End/Backspace/Delete/Ctrl editing keys edit the query in
        // place, and no unhandled control or navigation key may fall through to
        // `encode_key -> write_input` or pull a parked viewport back to the bottom.
        if self.search_captures_keyboard() {
            let bar_alt = modifiers.alt && !modifiers.control && !modifiers.platform;
            let ctrl_only = modifiers.control && !modifiers.alt && !modifiers.platform;
            let secondary_only = ((modifiers.control && !modifiers.platform)
                || (modifiers.platform && !modifiers.control))
                && !modifiers.alt;
            if bar_alt && keystroke.key == "w" && !event.is_held {
                self.toggle_window_search(window, cx);
                cx.stop_propagation();
                return;
            }
            // Escape closes the bar from any of its parts, one layer at a time (ADR-5).
            if keystroke.key == "escape" && plain {
                self.close_search(window, cx);
                cx.stop_propagation();
                return;
            }
            // Tab and Shift+Tab walk the bar's parts: the query, the two match
            // arrows, the switches, the clear control while there is something to
            // clear, and the close button (ADR-6). Past the close control the walk
            // continues into the command blocks panel when there is one: the panel
            // is the bar's own list, so its keyboard order follows the bar's.
            if keystroke.key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform
            {
                if !modifiers.shift
                    && self.window_search.is_none()
                    && self.search_part == SearchPart::Close
                    && self.core.shows_command_blocks()
                {
                    self.search_focused = false;
                    self.enter_blocks(cx);
                } else {
                    self.step_search_part(!modifiers.shift, cx);
                    if self.search_part == SearchPart::Query {
                        window.focus(self.search_field.read(cx).focus_handle());
                    }
                }
                cx.stop_propagation();
                return;
            }
            // Away from the query the bar still owns every key: Enter or Space
            // activate the part the keyboard is on, once per press, and nothing else
            // edits the query or reaches the shell (R3).
            if self.search_part != SearchPart::Query {
                if matches!(keystroke.key.as_str(), "enter" | "space") && plain && !event.is_held {
                    self.activate_search_part(window, cx);
                }
                cx.stop_propagation();
                return;
            }
            match keystroke.key.as_str() {
                "enter" if plain && !modifiers.shift && self.window_search.is_some() => {
                    if !event.is_held {
                        self.choose_window_result(window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "up" | "down" if plain && self.window_search.is_some() => {
                    self.step_window_result(if keystroke.key == "up" { -1 } else { 1 }, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if plain => {
                    if modifiers.shift {
                        self.previous_search_hit(cx);
                    } else {
                        self.next_search_hit(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" if plain => {
                    self.delete_search_backward(cx);
                    cx.stop_propagation();
                    return;
                }
                "backspace" | "w" if ctrl_only && !modifiers.shift => {
                    self.delete_search_word_backward(cx);
                    cx.stop_propagation();
                    return;
                }
                "delete" if plain => {
                    self.delete_search_forward(cx);
                    cx.stop_propagation();
                    return;
                }
                "left" if plain => {
                    if let Some(sel) = self.take_search_selection() {
                        self.search_cursor = sel.start;
                    } else {
                        self.clamp_search_cursor();
                        self.search_cursor = self.prev_search_boundary(self.search_cursor);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "left" if ctrl_only => {
                    let start = self.take_search_selection().map_or_else(
                        || {
                            self.clamp_search_cursor();
                            self.search_cursor
                        },
                        |sel| sel.start,
                    );
                    self.search_cursor = self.prev_search_word_boundary(start);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "right" if plain => {
                    if let Some(sel) = self.take_search_selection() {
                        self.search_cursor = sel.end;
                    } else {
                        self.clamp_search_cursor();
                        self.search_cursor = self.next_search_boundary(self.search_cursor);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "right" if ctrl_only => {
                    let start = self.take_search_selection().map_or_else(
                        || {
                            self.clamp_search_cursor();
                            self.search_cursor
                        },
                        |sel| sel.end,
                    );
                    self.search_cursor = self.next_search_word_boundary(start);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "home" if plain => {
                    self.search_selection = None;
                    self.search_cursor = 0;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "end" if plain => {
                    self.search_selection = None;
                    self.search_cursor = self.search_query.len();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "a" if secondary_only && !modifiers.shift => {
                    if self.search_query.is_empty() {
                        self.search_selection = None;
                        self.search_cursor = 0;
                    } else {
                        let len = self.search_query.len();
                        self.search_selection = Some(0..len);
                        self.search_cursor = len;
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "c" if secondary_only && !modifiers.shift => {
                    if let Some(sel) = self.normalized_search_selection() {
                        let text = self.search_query[sel].to_owned();
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        self.last_copy = Some(text);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "e" if ctrl_only && !modifiers.shift => {
                    self.search_selection = None;
                    self.search_cursor = self.search_query.len();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "u" if ctrl_only && !modifiers.shift => {
                    let cut_to = self.take_search_selection().map_or_else(
                        || {
                            self.clamp_search_cursor();
                            self.search_cursor
                        },
                        |sel| sel.end,
                    );
                    if cut_to > 0 {
                        self.search_query.drain(..cut_to);
                        self.search_cursor = 0;
                        self.refresh_search(true);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "k" if ctrl_only && !modifiers.shift => {
                    let cut_from = self.take_search_selection().map_or_else(
                        || {
                            self.clamp_search_cursor();
                            self.search_cursor
                        },
                        |sel| sel.start,
                    );
                    if cut_from < self.search_query.len() {
                        self.search_query.truncate(cut_from);
                        self.search_cursor = cut_from;
                        self.refresh_search(true);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "c" if bar_alt && !modifiers.shift => {
                    self.toggle_case_sensitive(cx);
                    cx.stop_propagation();
                    return;
                }
                "r" if bar_alt && !modifiers.shift => {
                    self.toggle_regex(cx);
                    cx.stop_propagation();
                    return;
                }
                "g" if ctrl_only && modifiers.shift => {
                    self.next_search_hit(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if modifiers.platform {
                        return;
                    }
                    // Consume any control, alt, navigation or function key so it can
                    // never fall through to the shell. Plain printable characters stay
                    // un-stopped so GPUI's input handler commits them into the query.
                    let encoded = Key::from_name(&keystroke.key)
                        .is_some_and(|key| encode_key(key, modifiers, self.core.mode()).is_some());
                    if modifiers.control || modifiers.alt || encoded {
                        cx.stop_propagation();
                    }
                    return;
                }
            }
        }

        // The physical menu key and Shift+F10 open the right-click menu at the
        // cursor row on the primary screen only, and only while no floating layer
        // is up: a full-screen program owns its keys, where they reach it unchanged
        // (ADR-4), and an open find bar - even one that does not hold the keyboard -
        // is a layer the key is spent on rather than a surface a menu stacks over
        // (ADR-5).
        if !self.alternate_screen() && menu_key_pressed {
            if self.search_open {
                cx.stop_propagation();
                return;
            }
            self.open_context_menu_at_cursor(cx);
            cx.stop_propagation();
            return;
        }

        // Escape closes the failure hint first, once; the next Escape is the
        // shell's again (R2).
        if keystroke.key == "escape" && plain && !modifiers.shift && self.failure_hint_shown() {
            self.dismiss_failure_hint(cx);
            cx.stop_propagation();
            return;
        }

        // The terminal's own clipboard and search keys arrive as actions, so the
        // settings page can rebind or unbind them (R5). These confirm or cancel a
        // paste and step through search hits; they are not Ctrl+L, which stays
        // program input below. Ctrl+C reaches here only when nothing is selected,
        // and then it is the program's interrupt.
        if modifiers.control && modifiers.shift {
            match keystroke.key.as_str() {
                "enter" if self.pending_paste.is_some() => {
                    self.confirm_paste(cx);
                    cx.stop_propagation();
                    return;
                }
                "backspace" if self.pending_paste.is_some() => {
                    self.cancel_paste(cx);
                    cx.stop_propagation();
                    return;
                }
                "g" if self.search_open && !self.alternate_screen() => {
                    self.next_search_hit(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if modifiers.platform {
            return;
        }

        if modifiers.shift {
            let page = i32::try_from(self.grid.rows).unwrap_or(24);
            match keystroke.key.as_str() {
                "insert" if !modifiers.control && !modifiers.alt => {
                    self.paste(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "pageup" => {
                    self.core.scroll(page);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "pagedown" => {
                    self.core.scroll(-page);
                    if self.core.display_offset() == 0 {
                        self.unseen_output = false;
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        if plain
            && !modifiers.shift
            && !self.path_completion.candidates.is_empty()
            && matches!(
                keystroke.key.as_str(),
                "tab" | "right" | "up" | "down" | "escape"
            )
        {
            match keystroke.key.as_str() {
                "escape" => {
                    self.dismiss_path_completion();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    let len = self.path_completion.candidates.len();
                    self.path_completion.selected = if self.path_completion.selected == 0 {
                        len.saturating_sub(1)
                    } else {
                        self.path_completion.selected - 1
                    };
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" => {
                    let len = self.path_completion.candidates.len();
                    self.path_completion.selected =
                        (self.path_completion.selected + 1) % len.max(1);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "tab" => {
                    if self.accept_selected_path_completion(cx) {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                "right"
                    if self.history_completion().is_none()
                        && self.accept_selected_path_completion(cx) =>
                {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        if plain
            && !modifiers.shift
            && matches!(keystroke.key.as_str(), "right" | "escape")
            && let Some(suffix) = self.history_completion()
        {
            if keystroke.key == "right" {
                let text = suffix.to_owned();
                self.write_input(text.as_bytes(), cx);
                // What the suggestion typed here is typed into the other members as
                // text: their own histories would complete something else (R1).
                self.offer_broadcast(BroadcastInput::Text(text), cx);
            } else {
                self.core.dismiss_history_completion();
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(key) = Key::from_name(&keystroke.key)
            && let Some(bytes) = encode_key(key, modifiers, self.core.mode())
        {
            self.write_input(&bytes, cx);
            // The key itself, not these bytes, is what the other members receive: each
            // encodes it with the cursor-key mode its own program set (R1).
            self.offer_broadcast(BroadcastInput::Key(keystroke.clone()), cx);
            // The key was consumed as a terminal key, so the text-input path must not
            // run for it as well: Return would otherwise be sent twice.
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Hands user input to the window when this pane broadcasts (R1).
    fn offer_broadcast(&mut self, input: BroadcastInput, cx: &mut Context<Self>) {
        if self.broadcasting {
            cx.emit(PaneRequest::Broadcast(input));
        }
    }

    /// Joins or leaves the broadcast group of this pane's tab (R1).
    ///
    /// Only the window calls this; leaving does not touch a paste already waiting, whose
    /// dialog still asks the window which panes are in the group when it is answered.
    pub fn set_broadcasting(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.broadcasting != on {
            self.broadcasting = on;
            cx.notify();
        }
    }

    /// Whether this pane hands what the user types to its broadcast group (R1).
    #[must_use]
    pub fn is_broadcasting(&self) -> bool {
        self.broadcasting
    }

    /// Takes input another member of the broadcast group received from the user (R1).
    ///
    /// It is encoded here with this pane's own modes and written through the same user
    /// path a key pressed in this pane takes, so a serial line still gets its line
    /// ending and its local echo. A pane that is not live takes nothing, and nothing is
    /// kept for later: a session that comes back is not sent what it missed. Returns
    /// whether the pane was live.
    pub fn receive_broadcast(&mut self, input: &BroadcastInput, cx: &mut Context<Self>) -> bool {
        if !self.state.accepts_input() {
            return false;
        }
        match input {
            BroadcastInput::Key(keystroke) => {
                let modifiers = KeyModifiers {
                    shift: keystroke.modifiers.shift,
                    control: keystroke.modifiers.control,
                    alt: keystroke.modifiers.alt,
                    platform: keystroke.modifiers.platform,
                };
                if let Some(key) = Key::from_name(&keystroke.key)
                    && let Some(bytes) = encode_key(key, modifiers, self.core.mode())
                {
                    self.write_input(&bytes, cx);
                }
            }
            BroadcastInput::Text(text) => {
                let bytes = encode_text(text);
                self.write_input(&bytes, cx);
            }
            BroadcastInput::Paste(text) => {
                self.write_paste(text, cx);
            }
            BroadcastInput::Command { text, execute } => {
                self.write_snippet(text, *execute, cx);
            }
        }
        cx.notify();
        true
    }

    /// Sends text to the program as if it had been typed.
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.write_input(text.as_bytes(), cx);
    }

    /// Turns the colouring of addresses, links and failures in plain output on or off.
    pub fn set_highlight(&mut self, on: bool, cx: &mut Context<Self>) {
        self.core.set_highlight(on);
        cx.notify();
    }

    /// Takes the shortcuts in force, so the toolbar describes the keys the window
    /// really answers (R5).
    pub fn set_shortcuts(&mut self, shortcuts: TerminalShortcuts, cx: &mut Context<Self>) {
        if self.shortcuts != shortcuts {
            self.shortcuts = shortcuts;
            cx.notify();
        }
    }

    /// A tooltip line naming the shortcut, or just the action when it is unbound.
    fn with_shortcut(label: &str, shortcut: &Option<String>) -> String {
        match shortcut {
            Some(shortcut) => format!("{label} ({shortcut})"),
            None => label.to_owned(),
        }
    }

    /// Puts the selection on the clipboard.
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.core.selection_text().filter(|text| !text.is_empty()) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.last_copy = Some(text);
        cx.notify();
    }

    /// The keyboard copy: copies a selection and clears it, so a second press is the
    /// program's interrupt. Returns whether there was anything to copy.
    fn copy_selection_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.search_captures_keyboard() {
            self.sync_search_selection_from_field(window, cx);
            if let Some(sel) = self.normalized_search_selection() {
                let text = self.search_query[sel].to_owned();
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                self.last_copy = Some(text);
                cx.notify();
            }
            return true;
        }
        if !self
            .core
            .selection_text()
            .is_some_and(|text| !text.is_empty())
        {
            // A highlight over blank cells holds nothing to copy; it goes, and the
            // key is the program's.
            if self.core.has_selection() {
                self.core.clear_selection();
                cx.notify();
            }
            return false;
        }
        self.copy_selection(cx);
        self.core.clear_selection();
        cx.notify();
        true
    }

    /// Sends pasted text, or holds it when it is multi-line or high-risk.
    ///
    /// Holding it writes nothing. Confirmation encodes with the mode the program
    /// has set at confirm time, and only into this pane.
    ///
    /// While the find bar holds the keyboard, pasted text edits the query instead:
    /// a copy-pasted command must not reach the shell just because the bar was open
    /// (R1).
    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if self.search_captures_keyboard() {
            if let Some(text) = item.text().filter(|text| !text.is_empty()) {
                // Line breaks have no meaning in a query: a pasted block becomes one
                // line, inserted natively through TextField so cursor position and
                // undo/redo history stay intact (R4).
                let query = single_line_query(&text);
                self.search_field.update(cx, |field, cx| {
                    use gpui::EntityInputHandler as _;
                    field.replace_text_in_range(None, &query, window, cx);
                });
                self.sync_search_selection_from_field(window, cx);
            }
            // Image-only or empty clipboards are ignored while the find bar owns the
            // keyboard so neither Ctrl+V (0x16) nor a remote image upload leaks to the
            // shell behind the bar (R3).
            return;
        }
        let text = item.text().filter(|text| !text.is_empty());
        let image = item.into_entries().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(image) => Some(image),
            _ => None,
        });
        let prefer_image = image.is_some()
            && text
                .as_deref()
                .is_none_or(clipboard_text_is_unreadable_sandbox_path);
        if !prefer_image && let Some(text) = text {
            self.stage_paste(&text, cx);
            return;
        }
        // An image. A program here (an AI command line, an editor) reads the
        // clipboard itself when it sees Ctrl+V, as in other terminals; a server
        // cannot, so the window uploads the image and types its path.
        let Some(image) = image else {
            return;
        };
        match self.origin {
            PaneOrigin::Local(_) => {
                // Sandboxed macOS apps (such as Telegram) place both an unreadable
                // `public.file-url` under `Library/Containers/` and raw image bytes on
                // NSPasteboard. Rewriting the clipboard with only the image entry strips
                // the unreadable file URL so CLI tools reading the pasteboard on Ctrl+V
                // do not hit `operation not permitted`.
                #[cfg(target_os = "macos")]
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
                self.write_input(&[0x16], cx);
            }
            PaneOrigin::Remote { .. } => cx.emit(PaneRequest::PasteImage(image)),
            // A serial device has no clipboard to read and no channel to upload over, so
            // an image pasted here goes nowhere and is not claimed to have gone
            // anywhere (R21: no file capability for a serial session). A Telnet
            // session has no file channel either (R6).
            PaneOrigin::Serial { .. } | PaneOrigin::Telnet { .. } => {}
        }
    }

    /// Files dropped on the terminal: on a server reached over SSH, uploaded over its
    /// file channel first; in a local shell, their paths typed at the cursor (R5); on
    /// a Telnet device or a serial line, sent with trzsz (R8).
    fn drop_paths(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        window.focus(&self.focus);
        match &self.origin {
            PaneOrigin::Remote { .. } => cx.emit(PaneRequest::UploadFiles(paths.to_vec())),
            // A local shell reads the files where they are: their paths are typed at
            // the cursor as the shell quotes them, with no line break, through the
            // paste path so bracketed paste and broadcast apply (R5).
            PaneOrigin::Local(shell) => {
                let mut readable = Vec::with_capacity(paths.len());
                let mut blocked = Vec::new();
                for path in paths {
                    if path_is_permission_denied(path) {
                        blocked.push(path.clone());
                    } else {
                        readable.push(path.clone());
                    }
                }
                if !blocked.is_empty() {
                    cx.emit(PaneRequest::UnreadableDroppedPaths(blocked));
                }
                if !readable.is_empty() {
                    let quoting = ShellQuoting::for_shell(shell, cfg!(windows));
                    self.insert_dropped_paths(&readable, quoting, cx);
                }
            }
            // A Telnet device and a serial line have no file channel of their own: the
            // files go inside the terminal stream, with `trz` typed for them (R8).
            PaneOrigin::Serial { .. } | PaneOrigin::Telnet { .. } => {
                self.start_trzsz_upload(paths.to_vec(), cx);
            }
        }
    }

    /// Types `paths` at the cursor, quoted for the shell, then a space (R5).
    fn insert_dropped_paths(
        &mut self,
        paths: &[std::path::PathBuf],
        quoting: ShellQuoting,
        cx: &mut Context<Self>,
    ) {
        let mut text = paths
            .iter()
            .map(|path| quote_path_for_shell(&path.to_string_lossy(), quoting))
            .collect::<Vec<_>>()
            .join(" ");
        text.push(' ');
        self.stage_paste(&text, cx);
    }

    /// Drops files on the terminal, as a drag from the file manager does.
    #[cfg(test)]
    pub fn drop_paths_for_test(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_paths(paths, window, cx);
    }

    /// The presentation the user chose.
    #[must_use]
    pub fn presentation(&self) -> TerminalMode {
        self.core.presentation()
    }

    /// Applies a saved presentation without notifying. Used while the pane is built.
    pub fn apply_presentation(&mut self, mode: TerminalMode) {
        self.core.set_presentation(mode);
    }

    /// Switches classic and command-block presentation.
    ///
    /// The grid is not cleared. Command blocks appear only when the shell has
    /// reported them and the alternate screen is not up.
    pub fn set_presentation(&mut self, mode: TerminalMode, cx: &mut Context<Self>) {
        self.core.set_presentation(mode);
        cx.notify();
    }

    /// Offers `text` to this pane. A risky paste waits; a plain line is written.
    ///
    /// While this pane broadcasts, the paste is the group's: a held paste is confirmed
    /// once for every member, and one written at once is handed to the window for the
    /// others. A member whose own session is over still passes it on (R1).
    pub fn stage_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() || (!self.state.accepts_input() && !self.broadcasting) {
            return;
        }
        if paste_needs_confirmation(text) {
            self.set_pending_paste(Some(PendingPaste {
                text: text.to_owned(),
                target: self.origin.label().to_owned(),
                execute: false,
                broadcast: self.broadcasting,
                line_delay_ms: None,
            }));
            cx.notify();
            return;
        }
        self.set_pending_paste(None);
        self.write_paste(text, cx);
        self.offer_broadcast(BroadcastInput::Paste(text.to_owned()), cx);
        cx.notify();
    }

    /// Offers a saved command to this pane (R6).
    ///
    /// `execute` is the only difference between the palette's two actions: inserting
    /// types the body and submits nothing, running types it and sends one line break.
    /// The body's own trailing line breaks are dropped first, so a command saved with a
    /// final newline cannot run just because it was inserted; running then adds exactly
    /// one break, so the command reaches the shell once rather than once per stored line
    /// ending.
    ///
    /// Every run, and any multi-line or risky insertion, is confirmed like a paste —
    /// the same prompt, the same pane, the same rule that cancelling writes nothing.
    ///
    /// The answer says whether the bytes are in this pane now: the window reports a
    /// command as inserted or sent only for [`SnippetOffer::Written`], because a body
    /// waiting behind the prompt has not arrived anywhere yet.
    #[must_use]
    pub fn stage_snippet(
        &mut self,
        body: &str,
        execute: bool,
        cx: &mut Context<Self>,
    ) -> SnippetOffer {
        self.stage_snippet_with_options(
            body,
            execute,
            shellune_core::SnippetSendMode::AllAtOnce,
            0,
            cx,
        )
    }

    /// Offers a saved command with explicit send mode and inter-line delay (R6).
    #[must_use]
    pub fn stage_snippet_with_options(
        &mut self,
        body: &str,
        execute: bool,
        send_mode: shellune_core::SnippetSendMode,
        line_delay_ms: u32,
        cx: &mut Context<Self>,
    ) -> SnippetOffer {
        let broadcast = self.broadcasting;
        let line_delay = (execute && send_mode == shellune_core::SnippetSendMode::LineByLine)
            .then_some(line_delay_ms);
        self.stage_command_with_delay(body, execute, execute, broadcast, line_delay, cx)
    }

    /// Stages a command into this terminal with optional mandatory confirmation (R3, R6).
    ///
    /// When `always_confirm` is `true` (used for Runbook "Confirm & Run" and AI
    /// "Confirm & Run"), even single-line commands wait behind the explicit
    /// `PendingPaste` confirmation dialog before any bytes are written.
    ///
    /// A command staged this way is for this pane only, even while it broadcasts: a
    /// runbook or an assistant names the session it means.
    #[must_use]
    pub fn stage_command_confirmed(
        &mut self,
        body: &str,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) -> SnippetOffer {
        self.stage_command_with_delay(body, execute, always_confirm, false, None, cx)
    }

    /// Stages a command, for this pane alone or, with `broadcast`, for its group (R1, R6).
    fn stage_command_with_delay(
        &mut self,
        body: &str,
        execute: bool,
        always_confirm: bool,
        broadcast: bool,
        line_delay_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> SnippetOffer {
        // The body arrives as it is saved; the rule about its trailing line breaks lives in
        // one place so the editor, the list and this pane cannot disagree about what will
        // be typed.
        let trimmed = crate::app::snippets::body_for_terminal(body);
        if trimmed.trim().is_empty() {
            return SnippetOffer::Empty;
        }
        if always_confirm || paste_needs_confirmation(trimmed) {
            self.set_pending_paste(Some(PendingPaste {
                text: trimmed.to_owned(),
                target: self.origin.label().to_owned(),
                execute,
                broadcast,
                line_delay_ms,
            }));
            cx.notify();
            return SnippetOffer::Waiting;
        }
        self.set_pending_paste(None);
        self.write_snippet(trimmed, execute, cx);
        if broadcast {
            self.offer_broadcast(
                BroadcastInput::Command {
                    text: trimmed.to_owned(),
                    execute,
                },
                cx,
            );
        }
        cx.notify();
        SnippetOffer::Written
    }

    fn record_accepted_input(&mut self, bytes: &[u8]) {
        let input = &mut self.progress.input;
        if input.line.requires_prompt && !input.draft && self.core.at_empty_shell_prompt() {
            input.line = ShellInputLine::default();
        }
        input.line.observe(bytes);
        input.revision = input.revision.wrapping_add(1);
        input.last_unreviewed = input.revision;
        input.draft = !matches!(bytes.last(), Some(b'\r' | b'\n' | 3));
        let submitted = bytes.iter().filter(|b| matches!(b, b'\r' | b'\n')).count();
        if submitted > 0 {
            let first = self.core.submission_block_id(input.reserved);
            input.reserved = Some(first.after(submitted - 1));
            // Arbitrary input can submit several lines or be consumed by a
            // running program. Never infer ownership until the shell catches up.
            input.uncertain = true;
        }
    }

    pub fn input_revision(&self) -> u64 {
        self.progress.input.revision
    }

    pub fn last_unreviewed_input(&self) -> u64 {
        self.progress.input.last_unreviewed
    }

    pub fn has_unsubmitted_input(&self) -> bool {
        self.progress.input.draft
            || self.core.has_unsubmitted_input()
            || (self.progress.input.line.requires_prompt && !self.core.at_empty_shell_prompt())
    }

    /// Queue a reviewed draft without submitting it to the shell.
    #[must_use]
    pub fn insert_reviewed_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        !text.is_empty() && self.write_paste(text, cx)
    }

    /// Only an unambiguous, single-line submission can own a block. A
    /// successful write without such a block must never return shell output.
    pub fn submit_reviewed_command(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<Option<CommandBlockId>, ReviewedInputError> {
        if self.has_unsubmitted_input() {
            return Err(ReviewedInputError::Draft);
        }
        let trimmed = crate::app::snippets::body_for_terminal(text);
        let first_block = self.core.submission_block_id(None).get();
        let input = &self.progress.input;
        let previous_input = input.last_unreviewed;
        let certain = !self.core.in_command_output()
            && !trimmed.contains(['\r', '\n'])
            && (!input.uncertain
                || input
                    .reserved
                    .is_none_or(|last| self.core.submission_block_id(None).get() > last.get()));
        if trimmed.trim().is_empty() || !self.write_snippet(trimmed, true, cx) {
            return Err(ReviewedInputError::Refused);
        }
        if certain {
            // Consecutive reviewed single-line writes have distinct reserved
            // blocks. Any other input invalidates outstanding attribution.
            self.progress.input.last_unreviewed = previous_input;
        }
        self.progress.input.uncertain = !certain;
        let reserved = self.progress.input.reserved.filter(|_| certain);
        let run =
            (self.command_history_enabled && !looks_like_secret_command(trimmed)).then(|| {
                self.next_history_run = self.next_history_run.wrapping_add(1);
                self.next_history_run
            });
        // Without shell integration no block ever ends; the list stays short anyway.
        const MAX_REVIEWED_HISTORY: usize = 64;
        if self.reviewed_history.len() >= MAX_REVIEWED_HISTORY {
            self.reviewed_history.remove(0);
        }
        let last_block = self
            .progress
            .input
            .reserved
            .map_or(first_block, CommandBlockId::get);
        self.reviewed_history.push(ReviewedHistory {
            command: trimmed.trim().to_owned(),
            blocks: first_block.min(last_block)..=last_block,
            certain,
            run,
        });
        if run.is_some() {
            cx.emit(PaneRequest::RecordCommandHistory {
                command: trimmed.to_owned(),
                automated: true,
                cwd: self.core.directory().map(str::to_owned),
                exit_code: None,
                run,
            });
        }
        Ok(reserved)
    }

    /// Writes the held paste into this pane only.
    ///
    /// Returns whether a paste was waiting. The bytes go through this pane's
    /// source, so another session cannot receive them.
    pub fn confirm_paste(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.set_pending_paste(None) else {
            return false;
        };
        self.write_confirmed(pending, cx);
        cx.notify();
        true
    }

    /// Writes a paste the user confirmed, and hands it to the window for the other
    /// members when it was offered while broadcasting (R1).
    fn write_confirmed(&mut self, pending: PendingPaste, cx: &mut Context<Self>) {
        if pending.execute
            && let Some(delay_ms) = pending.line_delay_ms
        {
            let lines: Vec<String> = pending
                .text
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .split('\n')
                .map(str::to_owned)
                .collect();
            if lines.len() > 1 {
                self.start_line_sender(lines, delay_ms, pending.broadcast, cx);
                return;
            }
        }
        if pending.execute {
            self.write_snippet(&pending.text, true, cx);
        } else {
            self.write_paste(&pending.text, cx);
        }
        if pending.broadcast {
            let input = if pending.execute {
                BroadcastInput::Command {
                    text: pending.text,
                    execute: true,
                }
            } else {
                BroadcastInput::Paste(pending.text)
            };
            cx.emit(PaneRequest::Broadcast(input));
        }
    }

    /// Starts sending `lines` one line at a time separated by `delay_ms` (R6).
    ///
    /// Line 1 is sent immediately; remaining lines wait `delay_ms` each and abort
    /// immediately if the user clicks Stop or the terminal disconnects.
    fn start_line_sender(
        &mut self,
        lines: Vec<String>,
        delay_ms: u32,
        broadcast: bool,
        cx: &mut Context<Self>,
    ) {
        if lines.is_empty() || !self.state.accepts_input() {
            self.line_sender = None;
            return;
        }
        self.next_line_sender_id = self.next_line_sender_id.wrapping_add(1);
        let sender_id = self.next_line_sender_id;
        let first = lines[0].clone();
        self.write_snippet(&first, true, cx);
        if broadcast {
            cx.emit(PaneRequest::Broadcast(BroadcastInput::Command {
                text: first,
                execute: true,
            }));
        }
        if lines.len() <= 1 {
            self.line_sender = None;
            cx.notify();
            return;
        }
        self.line_sender = Some(LineSender {
            id: sender_id,
            lines,
            sent: 1,
            broadcast,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(u64::from(delay_ms.max(1))))
                    .await;
                let keep_going = this
                    .update(cx, |pane, cx| pane.step_line_sender(sender_id, cx))
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn step_line_sender(&mut self, sender_id: u64, cx: &mut Context<Self>) -> bool {
        if !self.state.accepts_input() {
            if self.line_sender.is_some() {
                self.line_sender = None;
                cx.notify();
            }
            return false;
        }
        let Some(sender) = self.line_sender.as_mut() else {
            return false;
        };
        if sender.id != sender_id {
            return false;
        }
        let Some(next_line) = sender.lines.get(sender.sent).cloned() else {
            self.line_sender = None;
            cx.notify();
            return false;
        };
        let broadcast = sender.broadcast;
        sender.sent += 1;
        let finished = sender.sent >= sender.lines.len();
        if finished {
            self.line_sender = None;
        }
        self.write_snippet(&next_line, true, cx);
        if broadcast {
            cx.emit(PaneRequest::Broadcast(BroadcastInput::Command {
                text: next_line,
                execute: true,
            }));
        }
        cx.notify();
        !finished
    }

    /// Cancels an active segmented line-by-line snippet send immediately (R6).
    pub fn stop_line_sender(&mut self, cx: &mut Context<Self>) -> bool {
        if self.line_sender.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Progress `(sent, total)` of an active segmented line-by-line snippet send (R6).
    #[must_use]
    pub fn line_sender_progress(&self) -> Option<(usize, usize)> {
        self.line_sender
            .as_ref()
            .filter(|_| self.state.accepts_input())
            .map(|sender| (sender.sent, sender.lines.len()))
    }

    /// Applies precompiled global custom keyword highlight rules to this pane (R5).
    pub fn set_global_custom_highlights(
        &mut self,
        rules: std::sync::Arc<shellune_terminal::CompiledCustomRules>,
        cx: &mut Context<Self>,
    ) {
        self.core.set_global_custom_highlights(rules);
        cx.notify();
    }

    /// Returns the raw session-scoped custom highlight rules for this pane (R5).
    #[must_use]
    pub fn session_custom_highlight_rules(&self) -> &[shellune_core::CustomHighlightRule] {
        &self.session_custom_rules
    }

    /// Replaces the session-scoped custom highlight rules on this pane (R5).
    pub fn set_session_custom_highlights(
        &mut self,
        raw: Vec<shellune_core::CustomHighlightRule>,
        compiled: std::sync::Arc<shellune_terminal::CompiledCustomRules>,
        cx: &mut Context<Self>,
    ) {
        self.session_custom_rules = raw;
        self.core.set_session_custom_highlights(compiled);
        cx.notify();
    }

    /// Updates the minimum and maximum command length bounds for inline history suggestions (R5).
    pub fn set_history_completion_bounds(
        &mut self,
        min_len: usize,
        max_len: usize,
        cx: &mut Context<Self>,
    ) {
        self.core.set_history_completion_bounds(min_len, max_len);
        cx.notify();
    }

    /// Enables or disables cross-session command history recording and menu entry on this pane.
    pub fn set_command_history_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.command_history_enabled == enabled {
            return;
        }
        self.command_history_enabled = enabled;
        cx.notify();
    }

    /// Enables or disables inline ghost command history suggestions on this pane.
    pub fn set_inline_history_suggestions_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.inline_history_suggestions_enabled == enabled {
            return;
        }
        self.inline_history_suggestions_enabled = enabled;
        cx.notify();
    }

    /// Enables or disables async path completion popups and ghost suffixes on this pane.
    pub fn set_path_completion_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.path_completion_enabled == enabled {
            return;
        }
        self.path_completion_enabled = enabled;
        if !enabled {
            self.clear_path_completion();
        } else {
            self.path_completion.dismissed_key = None;
            self.refresh_path_completion(cx);
        }
        cx.notify();
    }

    /// Progress banner above the terminal grid while sending a multi-line snippet line by line (R6).
    fn line_sender_strip(&self, metrics: Metrics, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let (sent, total) = self.line_sender_progress()?;
        let ops = crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(self.locale);
        let text = crate::app::copy::fill(
            ops.snippet_sending_progress,
            &[
                ("current", &sent.to_string()),
                ("total", &total.to_string()),
            ],
        );
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::HALF))
                .bg(theme::swatch(shell_palette::CHROME))
                .border_b_1()
                .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.8))
                .text_size(metrics.caption_size())
                .debug_selector(|| "terminal.line_sender".to_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .flex_1()
                        .min_w_0()
                        .child(components::loading_indicator(metrics))
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                                .debug_selector(|| "terminal.line_sender.text".to_owned())
                                .child(SharedString::from(text)),
                        ),
                )
                .child(
                    components::compact_button(
                        ops.snippet_stop_sending,
                        components::Variant::Danger,
                        metrics,
                    )
                    .id("terminal.line_sender.stop")
                    .debug_selector(|| "terminal.line_sender.stop".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.stop_line_sender(cx);
                    })),
                ),
        )
    }

    /// Enables or disables SFTP-backed async path completion on SSH sessions (R5).
    pub fn set_sftp_path_completion_enabled(&mut self, enabled: bool) {
        self.sftp_path_completion_enabled = enabled;
        if !enabled {
            self.clear_path_completion();
        }
    }

    fn login_script_running(&self) -> bool {
        use crate::app::automation::ScriptStatus;
        matches!(
            self.automation.model.script_status(),
            Some(ScriptStatus::Running { .. } | ScriptStatus::WaitingForVault { .. })
        )
    }

    /// Emits `PaneRequest::RecordCommandHistory` for newly completed OSC 133/633
    /// command blocks in chronological order, excluding alternate screens, hidden-flag
    /// password inputs, login scripts, and obvious secret-bearing commands (R5).
    fn record_finished_blocks_to_history(
        &mut self,
        commands_finished: usize,
        cx: &mut Context<Self>,
    ) {
        let limit = commands_finished.saturating_add(4).min(64);
        if !self.command_history_enabled || self.alternate_screen() || self.login_script_running() {
            // Advance past finished blocks emitted while command history is disabled or during
            // alternate-screen / login-script execution so suppressed commands cannot be harvested
            // on a later drain.
            let (_, blocks) = self.core.recent_command_blocks(limit);
            if let Some(newest) = blocks
                .rev()
                .find(|block| !matches!(block.status, shellune_terminal::BlockStatus::Running))
                && self
                    .last_recorded_history_block
                    .is_none_or(|last| newest.id.get() > last.get())
            {
                self.last_recorded_history_block = Some(newest.id);
            }
            self.forget_finished_reviews();
            return;
        }
        let fallback_cwd = self.core.directory().map(str::to_owned);
        let min_id = self.last_recorded_history_block.map(CommandBlockId::get);
        let pending: Vec<(CommandBlockId, String, Option<String>, Option<i32>)> = {
            let (_, blocks) = self.core.recent_command_blocks(limit);
            blocks
                .filter(|block| !matches!(block.status, shellune_terminal::BlockStatus::Running))
                .filter(|block| min_id.is_none_or(|last| block.id.get() > last))
                .map(|block| {
                    let exit_code = match block.status {
                        shellune_terminal::BlockStatus::Exited(code) => Some(code),
                        _ => None,
                    };
                    let cwd = block.cwd.clone().or_else(|| fallback_cwd.clone());
                    (block.id, block.command.trim().to_owned(), cwd, exit_code)
                })
                .collect()
        };
        for (id, cmd, cwd, exit_code) in pending {
            self.last_recorded_history_block = Some(id);
            if let Some(at) = self
                .reviewed_history
                .iter()
                .position(|reviewed| reviewed.owns(id, &cmd))
            {
                let reviewed = &self.reviewed_history[at];
                // Only the block reserved for the submission, holding its very text,
                // says how it ended. Anything less certain stays unknown.
                let result = (reviewed.certain && reviewed.command == cmd)
                    .then_some(reviewed.run)
                    .flatten()
                    .zip(exit_code);
                if reviewed.certain || !reviewed.command.contains('\n') {
                    self.reviewed_history.remove(at);
                }
                if let Some((run, exit_code)) = result {
                    cx.emit(PaneRequest::FinishCommandHistory { run, exit_code });
                }
                continue;
            }
            if cmd.is_empty() || looks_like_secret_command(&cmd) {
                continue;
            }
            cx.emit(PaneRequest::RecordCommandHistory {
                command: cmd,
                automated: false,
                cwd,
                exit_code,
                run: None,
            });
        }
        self.forget_finished_reviews();
    }

    /// Drops the submissions whose blocks have all gone by.
    fn forget_finished_reviews(&mut self) {
        if let Some(last) = self.last_recorded_history_block {
            self.reviewed_history
                .retain(|reviewed| *reviewed.blocks.end() > last.get());
        }
    }

    fn eligible_path_completion_token(&self) -> Option<shellune_terminal::PathCompletionToken> {
        if !self.path_completion_enabled
            || !self.state.accepts_input()
            || self.alternate_screen()
            || self.search_open
            || self.pending_paste.is_some()
            || self.menu.is_some()
            || self.more_menu.is_some()
            || self.login_script_running()
        {
            return None;
        }
        match &self.origin {
            PaneOrigin::Local(_) => {
                if cfg!(windows) {
                    return None;
                }
            }
            PaneOrigin::Remote { .. } => {
                if !self.sftp_path_completion_enabled || self.shared_ssh_transport().is_none() {
                    return None;
                }
            }
            PaneOrigin::Serial { .. } | PaneOrigin::Telnet { .. } => return None,
        }
        self.core.path_completion_token(self.marked.is_some())
    }

    fn clear_path_completion(&mut self) {
        self.path_completion.generation = self.path_completion.generation.wrapping_add(1);
        self.path_completion.token_key.clear();
        self.path_completion.candidates.clear();
        self.path_completion.selected = 0;
        self.path_completion.truncated = false;
    }

    fn dismiss_path_completion(&mut self) {
        self.path_completion.dismissed_key = Some(self.path_completion.token_key.clone());
        self.path_completion.candidates.clear();
        self.path_completion.selected = 0;
        self.path_completion.truncated = false;
    }

    fn accept_selected_path_completion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(candidate) = self
            .path_completion
            .candidates
            .get(self.path_completion.selected)
            .cloned()
        else {
            return false;
        };
        self.clear_path_completion();
        if candidate.insert_suffix.is_empty() {
            return false;
        }
        self.write_input(candidate.insert_suffix.as_bytes(), cx);
        self.offer_broadcast(BroadcastInput::Text(candidate.insert_suffix), cx);
        true
    }

    /// Debounces (120 ms) and dispatches bounded asynchronous directory listing
    /// for local POSIX shells and SFTP-enabled SSH sessions (R5).
    fn refresh_path_completion(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.eligible_path_completion_token() else {
            if !self.path_completion.candidates.is_empty()
                || !self.path_completion.token_key.is_empty()
            {
                self.clear_path_completion();
                cx.notify();
            }
            return;
        };
        let key = format!("{}\0{}", token.directory.path(), token.raw_prefix);
        if self.path_completion.dismissed_key.as_deref() == Some(key.as_str()) {
            return;
        }
        if self.path_completion.token_key == key {
            return;
        }
        self.path_completion.dismissed_key = None;
        self.path_completion.token_key = key.clone();
        self.path_completion.generation = self.path_completion.generation.wrapping_add(1);
        self.path_completion.candidates.clear();
        self.path_completion.selected = 0;
        self.path_completion.truncated = false;
        let generation = self.path_completion.generation;
        let is_local = matches!(self.origin, PaneOrigin::Local(_));
        let transport = (!is_local).then(|| self.shared_ssh_transport()).flatten();
        let target_dir =
            resolve_completion_dir(token.directory.path(), &token.dir_prefix, is_local);
        let entry_prefix = token.entry_prefix.clone();
        let quote = token.quote;
        let directories_only = token.directories_only;

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let still_current = this
                .read_with(cx, |pane, _| pane.path_completion.generation == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let listing = if is_local {
                cx.background_executor()
                    .spawn(async move { list_local_path_entries(&target_dir, 2_000) })
                    .await
            } else if let Some(transport) = transport {
                list_remote_sftp_path_entries(transport, target_dir, 2_000).await
            } else {
                return;
            };
            let Some((raw_entries, truncated)) = listing else {
                return;
            };
            let candidates =
                build_path_candidates(raw_entries, &entry_prefix, quote, directories_only, 8);
            let _ = this.update(cx, |pane, cx| {
                if pane.path_completion.generation != generation
                    || pane.path_completion.token_key != key
                    || pane.eligible_path_completion_token().is_none()
                {
                    return;
                }
                pane.path_completion.candidates = candidates;
                pane.path_completion.selected = 0;
                pane.path_completion.truncated = truncated;
                cx.notify();
            });
        })
        .detach();
    }

    fn path_completion_overlay(
        &self,
        snapshot: &Snapshot,
        cursor: shellune_terminal::RenderedCursor,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if self.path_completion.candidates.is_empty() {
            return None;
        }
        let metrics = theme::metrics();
        let cell = self.cell.sanitized();
        let ops = crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(self.locale);
        let max_rows = snapshot.rows.len();
        let show_above = cursor.row + 7 >= max_rows && cursor.row > 4;
        let top = if show_above {
            px((cursor.row.saturating_sub(6)) as f32 * cell.height)
        } else {
            px((cursor.row + 1) as f32 * cell.height)
        };
        const PATH_COMPLETION_MIN_WIDTH: f32 = 220.0;
        const PATH_COMPLETION_MAX_WIDTH: f32 = 340.0;
        let left = px((cursor.column as f32 * cell.width).min(280.0));
        let mut card = div()
            .absolute()
            .left(left)
            .top(top)
            .min_w(metrics.scale(PATH_COMPLETION_MIN_WIDTH))
            .max_w(metrics.scale(PATH_COMPLETION_MAX_WIDTH))
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(shell_palette::SURFACE))
            .border_1()
            .border_color(theme::swatch(shell_palette::BORDER))
            .flex()
            .flex_col()
            .gap(px(components::HAIRLINE_WIDTH))
            .debug_selector(|| "terminal.path-completion".to_owned())
            .child(
                div()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(ops.path_complete_heading),
            );
        for (idx, item) in self.path_completion.candidates.iter().enumerate() {
            let selected = idx == self.path_completion.selected;
            let suffix = item.insert_suffix.clone();
            let display = if item.is_dir {
                format!("{}/", item.name)
            } else {
                item.name.clone()
            };
            card = card.child(
                div()
                    .id(SharedString::from(format!("terminal.path_cand.{idx}")))
                    .debug_selector(move || format!("terminal.path_cand.{idx}"))
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(theme::swatch_over(
                            shell_palette::SURFACE_SELECTED,
                            shell_palette::SURFACE,
                        ))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.clear_path_completion();
                            if !suffix.is_empty() {
                                this.write_input(suffix.as_bytes(), cx);
                                this.offer_broadcast(BroadcastInput::Text(suffix.clone()), cx);
                            }
                            cx.notify();
                        }),
                    )
                    .child(crate::app::icons::icon(
                        if item.is_dir {
                            Icon::Folder
                        } else {
                            Icon::File
                        },
                        metrics.small_icon_size(),
                        theme::swatch(if item.is_dir {
                            shell_palette::ACCENT
                        } else {
                            shell_palette::TEXT_MUTED
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                            .child(SharedString::from(display)),
                    ),
            );
        }
        if self.path_completion.truncated {
            card = card.child(
                div()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(ops.path_complete_truncated),
            );
        }
        card = card.child(
            div()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .border_t_1()
                .border_color(theme::swatch(shell_palette::BORDER_SUBTLE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                .child(ops.path_complete_hint),
        );
        Some(card)
    }

    /// Current async path completion candidate names, for tests.
    #[cfg(all(test, unix))]
    #[must_use]
    pub fn path_completion_candidates_for_test(&self) -> Vec<String> {
        self.path_completion
            .candidates
            .iter()
            .map(|c| c.name.clone())
            .collect()
    }

    /// Writes `text` in place of the held paste: the user changed it in the dialog.
    ///
    /// What the dialog showed is what is written; an empty text writes nothing and
    /// drops the paste. Returns whether a paste was waiting.
    pub fn confirm_edited_paste(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(mut pending) = self.set_pending_paste(None) else {
            return false;
        };
        if !text.is_empty() {
            pending.text = text.to_owned();
            self.write_confirmed(pending, cx);
        }
        cx.notify();
        true
    }

    /// Drops a held paste. Nothing is written.
    pub fn cancel_paste(&mut self, cx: &mut Context<Self>) {
        if self.set_pending_paste(None).is_some() {
            cx.notify();
        }
    }

    fn set_pending_paste(&mut self, pending: Option<PendingPaste>) -> Option<PendingPaste> {
        self.paste_waiting
            .store(pending.is_some(), std::sync::atomic::Ordering::Relaxed);
        std::mem::replace(&mut self.pending_paste, pending)
    }

    /// Shared lock-free flag reflecting [`Self::awaits_paste_confirmation`] without borrowing the pane entity.
    #[must_use]
    pub fn paste_waiting_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.paste_waiting.clone()
    }

    /// The session a held paste would be sent to, when one is waiting.
    ///
    /// The window draws that answer in its dialog, so it is not test-only: the same
    /// value the pane holds is the value the dialog names and confirms into.
    #[must_use]
    pub fn pending_paste_target(&self) -> Option<&str> {
        self.pending_paste
            .as_ref()
            .map(|paste| paste.target.as_str())
    }

    /// Whether a paste or a saved command is waiting for the user's answer.
    ///
    /// The window reads this to keep its own "waiting for confirmation" note honest: the
    /// note leaves as soon as the prompt is answered either way.
    #[must_use]
    pub fn awaits_paste_confirmation(&self) -> bool {
        self.pending_paste.is_some()
    }

    /// The text a held paste would send.
    #[must_use]
    pub fn pending_paste_text(&self) -> Option<&str> {
        self.pending_paste.as_ref().map(|paste| paste.text.as_str())
    }

    /// Whether the held paste is a saved command that will run once it is confirmed.
    #[must_use]
    pub fn pending_paste_runs(&self) -> bool {
        self.pending_paste
            .as_ref()
            .is_some_and(|paste| paste.execute)
    }

    /// Whether the held paste answers for the whole broadcast group (R1).
    #[must_use]
    pub fn pending_paste_broadcasts(&self) -> bool {
        self.pending_paste
            .as_ref()
            .is_some_and(|paste| paste.broadcast)
    }

    /// Command blocks recorded from shell integration, including a running one (R6, R8).
    #[must_use]
    pub fn command_blocks(&self) -> Vec<CommandBlock> {
        self.core.command_blocks()
    }

    pub fn recent_command_blocks(
        &self,
        limit: usize,
    ) -> (
        usize,
        impl DoubleEndedIterator<Item = Cow<'_, CommandBlock>>,
    ) {
        self.core.recent_command_blocks(limit)
    }

    pub fn command_block(&self, id: CommandBlockId) -> Option<CommandBlock> {
        self.core.command_block(id)
    }

    /// Polling must not snapshot a running block's entire output on every tick.
    pub fn finished_command_block(&self, id: CommandBlockId) -> Option<CommandBlock> {
        self.core
            .command_block_meta(id)
            .filter(|meta| meta.status != BlockStatus::Running)
            .and_then(|_| self.core.command_block(id))
    }

    /// Current monotonic [`shellune_terminal::BlockBook`] generation counter (R7).
    #[allow(dead_code)]
    #[must_use]
    pub fn block_generation(&self) -> u64 {
        self.core.block_generation()
    }

    /// Current output and command-block progress snapshot (R7).
    #[allow(dead_code)]
    #[must_use]
    pub fn terminal_progress(&self) -> TerminalProgress {
        *self.progress.tx.borrow()
    }

    /// Subscribes to async output and command-block completion notifications (R7).
    #[allow(dead_code)]
    #[must_use]
    pub fn subscribe_progress(&self) -> tokio::sync::watch::Receiver<TerminalProgress> {
        self.progress.tx.subscribe()
    }

    /// Timestamp of the last processed output chunk on this pane, if any (R7).
    #[allow(dead_code)]
    #[must_use]
    pub fn last_output_at(&self) -> Option<std::time::Instant> {
        self.progress.last_output_at
    }

    /// Returns the newest finished command block recorded after `previous_completed_blocks`, if any (R7).
    #[allow(dead_code)]
    #[must_use]
    pub fn latest_completed_block_since(
        &self,
        previous_completed_blocks: u64,
    ) -> Option<CommandBlock> {
        if self.terminal_progress().completed_blocks <= previous_completed_blocks {
            return None;
        }
        let (_, recent) = self.core.recent_command_blocks(8);
        recent
            .rev()
            .find(|block| !matches!(block.status, BlockStatus::Running))
            .map(Cow::into_owned)
    }

    /// Why a block's rerun is not offered, in the pane's language; `None` when the
    /// command can be sent again (R2).
    ///
    /// The session's own state comes first: a disconnected or exited session cannot
    /// take input whatever the block says, and the reason the user reads is the one
    /// that actually gates the write.
    #[must_use]
    pub fn rerun_block_reason(&self, id: CommandBlockId) -> Option<&'static str> {
        let strings = self.locale.strings();
        if !self.state.accepts_input() {
            return Some(strings.terminal_rerun_not_live);
        }
        match self.core.rerun_check(id) {
            RerunCheck::Ready(_) => None,
            RerunCheck::Running => Some(strings.terminal_rerun_running),
            RerunCheck::Empty => Some(strings.terminal_rerun_empty),
            RerunCheck::Gone => Some(strings.terminal_rerun_gone),
        }
    }

    /// Scrolls the terminal viewport to reveal command block `id` in scrollback history (R4).
    ///
    /// Returns `true` if the block's command or output was located in current scrollback,
    /// `false` if it has been evicted or has no searchable text.
    pub fn jump_to_block(&mut self, id: CommandBlockId, cx: &mut Context<Self>) -> bool {
        let Some(block) = self.core.command_block(id) else {
            return false;
        };
        let needle = block
            .command
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .or_else(|| {
                block
                    .output
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
            });
        let Some(needle) = needle else {
            return false;
        };
        let Ok(hits) = self
            .core
            .search_history_positions(needle, SearchOptions::literal())
        else {
            return false;
        };
        let Some(hit) = hits.last() else {
            return false;
        };
        self.core.reveal_history(hit.line);
        cx.notify();
        true
    }

    /// Sends one block's command as a new execution (R2).
    ///
    /// The command goes through the same staging a saved command does: trailing line
    /// breaks are dropped, a plain single line is written once with exactly one
    /// carriage return, and a multi-line or control-character command waits for the
    /// paste confirmation, where cancelling writes nothing. The recorded block is
    /// not edited; a later integration marker, if the shell emits one, becomes a
    /// separate block. No success is reported — the shell's own markers are the
    /// only honest report — and a buffer that is full or a write that fails take the
    /// input paths every other write takes.
    pub fn rerun_block(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        if self.rerun_block_reason(id).is_some() {
            return;
        }
        let RerunCheck::Ready(command) = self.core.rerun_check(id) else {
            return;
        };
        // What the staging answers is not reported: a waiting confirmation speaks
        // for itself, and a written command is reported by the shell's own markers,
        // never by a success message the terminal would be inventing (R2).
        // A rerun repeats this pane's own history, so it is never broadcast (R1).
        let _ = self.stage_command_confirmed(&command, true, false, cx);
    }

    pub(super) fn command_target(&self) -> &str {
        self.origin.label()
    }

    pub(super) fn can_accept_draft(&self, tag: EventTag, revision: u64) -> bool {
        self.tag() == tag
            && self.input_revision() == revision
            && self.is_live()
            && !self.alternate_screen()
            && self.core.at_empty_shell_prompt()
            && !self.has_unsubmitted_input()
            && self.pending_paste.is_none()
            && self.marked.is_none()
    }

    pub(super) fn can_insert_draft(&self, text: &str) -> bool {
        if !text.chars().any(char::is_control) {
            return true;
        }
        // Without bracketed paste, even a newline within the body can
        // submit the preceding command. Never embed a bracket terminator.
        self.core.mode().contains(TermMode::BRACKETED_PASTE) && !text.contains(['\x1b', '\u{9b}'])
    }

    pub(super) fn write_block_draft(
        &mut self,
        text: &str,
        execute: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // Already reviewed in the draft editor. No broadcast or AI handoff.
        self.write_snippet(text, execute, cx)
    }

    fn write_paste(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let bytes = encode_paste(text, self.core.mode());
        self.write_input(&bytes, cx)
    }

    /// Types a saved command, and submits it when `execute` says so.
    ///
    /// `text` must already be free of trailing line breaks; the one break this sends is
    /// the submit that running asks for, and nothing else adds another.
    ///
    /// For clean single-line commands being executed immediately (`execute == true`),
    /// send raw encoded text + `\r` without bracketed-paste wrappers so PSReadLine
    /// (PowerShell 7), readline, and minimal shells never swallow the trailing Enter
    /// or leave the command unexecuted at the prompt. Multi-line executions under
    /// bracketed paste send the bracketed paste payload first and `\r` in a separate
    /// write while recording one logical submission.
    fn write_snippet(&mut self, text: &str, execute: bool, cx: &mut Context<Self>) -> bool {
        if execute {
            let clean_single_line =
                !text.contains(['\r', '\n']) && !text.bytes().any(|b| b < 0x20 || b == 0x7f);
            if clean_single_line {
                let mut bytes = shellune_terminal::encode_text(text);
                bytes.push(b'\r');
                return self.write_input(&bytes, cx);
            }
            if self.core.mode().contains(TermMode::BRACKETED_PASTE) && self.serial.is_none() {
                let paste_bytes = encode_paste(text, self.core.mode());
                if paste_bytes.is_empty() || !self.state.accepts_input() {
                    return false;
                }
                self.skip_remote_bootstrap(cx);
                self.wake_cursor(cx);
                self.reveal_input(cx);
                self.flush_protocol_writes(cx);
                if self.protocol_input_barrier() {
                    return false;
                }
                let accepted = self.write(&paste_bytes, cx) && self.write(b"\r", cx);
                if accepted {
                    let mut combined = paste_bytes;
                    combined.push(b'\r');
                    self.record_accepted_input(&combined);
                    self.core.note_command_input(&combined);
                }
                return accepted;
            }
        }
        let mut bytes = encode_paste(text, self.core.mode());
        if execute {
            bytes.push(b'\r');
        }
        self.write_input(&bytes, cx)
    }

    /// Whether the terminal is currently in the alternate screen (full-screen TUI).
    #[must_use]
    pub fn is_alternate_screen(&self) -> bool {
        self.alternate_screen()
    }

    fn alternate_screen(&self) -> bool {
        self.core.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Whether a floating layer of this pane owns the keyboard outright (ADR-5):
    /// an open menu, or the command blocks panel while it holds the keyboard.
    ///
    /// This is the one question every shortcut action and every text-input path
    /// asks before it acts. GPUI dispatches a key binding's action before the
    /// bubble-phase key listener that owns the menus, so a guard that lived only
    /// in `handle_key` would still let Ctrl+V paste into the shell behind an open
    /// menu. The find bar is not here on purpose: paste and copy have a defined
    /// meaning in its query, so they are the owner's own keys rather than leaks.
    fn overlay_owns_keyboard(&self) -> bool {
        self.menu.is_some()
            || self.more_menu.is_some()
            || self.blocks_focused
            || self.inline_ai_open()
    }

    /// Whether the search bar can open: a full-screen program owns its screen, so the
    /// palette offers no search there rather than an entry that does nothing.
    ///
    /// This is the one check every entry asks: the bar's button, the context menu, the
    /// palette and the shortcut (R1).
    pub(crate) fn can_search(&self) -> bool {
        !self.alternate_screen()
    }

    /// Whether counted output is still owed to an open bar on a screen that is
    /// searched. The full-screen program's grid is never searched, so output waiting
    /// there does not keep the poll loop awake.
    fn search_recount_waiting(&self) -> bool {
        self.output_search_pending && self.can_search()
    }

    /// Whether the alternate screen is up. Tests use this; the view reads the same flag.
    #[cfg(test)]
    #[must_use]
    pub fn alternate_for_test(&self) -> bool {
        self.alternate_screen()
    }

    /// Whether the block list is on screen. The alternate screen and classic mode hide it.
    #[cfg(test)]
    #[must_use]
    pub fn shows_blocks_for_test(&self) -> bool {
        !self.alternate_screen() && (self.search_open || self.core.shows_command_blocks())
    }

    /// Opens, re-focuses or closes the find bar (R1).
    ///
    /// A full-screen program owns the screen and its own keys, so an alternate-screen
    /// terminal never opens one: its contents are not this pane's history, and the
    /// keys the bar would take have to reach the program. When the bar is already open
    /// on screen while the terminal holds the keyboard, the shortcut returns focus to
    /// the query without discarding it; pressing it while the query already holds focus
    /// closes the bar.
    pub(crate) fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_search() {
            return;
        }
        if self.search_open {
            if self.search_focused {
                self.close_search(window, cx);
            } else {
                self.clamp_search_cursor();
                self.focus_search_query(window, cx);
                cx.notify();
            }
        } else {
            self.open_search(window, cx);
        }
    }

    fn search_captures_keyboard(&self) -> bool {
        self.search_focused && self.search_open && !self.alternate_screen()
    }

    /// The parts of the find bar in their Tab order; the clear control only exists
    /// while the query holds text (ADR-6).
    fn search_parts(&self) -> Vec<SearchPart> {
        let mut parts = vec![
            SearchPart::Query,
            SearchPart::Previous,
            SearchPart::Next,
            SearchPart::Case,
            SearchPart::Regex,
            SearchPart::Window,
        ];
        if !self.search_query.is_empty() {
            parts.push(SearchPart::Clear);
        }
        parts.push(SearchPart::Close);
        parts
    }

    /// Walks the find bar's parts forwards, or backwards with Shift (ADR-6).
    fn step_search_part(&mut self, forward: bool, cx: &mut Context<Self>) {
        let parts = self.search_parts();
        let at = parts
            .iter()
            .position(|part| *part == self.search_part)
            .unwrap_or(0);
        let len = parts.len();
        let next = if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        self.search_part = parts[next];
        cx.notify();
    }

    /// Activates the part of the find bar the keyboard is on: the same action its
    /// click runs (ADR-6).
    fn activate_search_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.search_part {
            SearchPart::Query => self.next_search_hit(cx),
            SearchPart::Previous => self.previous_search_hit(cx),
            SearchPart::Next => self.next_search_hit(cx),
            SearchPart::Case => self.toggle_case_sensitive(cx),
            SearchPart::Regex => self.toggle_regex(cx),
            SearchPart::Window => self.toggle_window_search(window, cx),
            SearchPart::Clear => self.clear_search_query(window, cx),
            SearchPart::Close => self.close_search(window, cx),
        }
    }

    /// Notes, as the right-click menu opens, the selected text it can offer to
    /// highlight. Read once: the selection can be the whole scrollback.
    fn note_menu_highlight(&mut self) {
        self.menu_highlight = self
            .core
            .selection_text()
            .as_deref()
            .and_then(highlightable_selection);
    }

    /// The rows of the right-click menu as it would be drawn now: entries and
    /// dividers in order, each entry with whether it can be activated (ADR-5).
    fn context_menu_rows(&self, cx: &mut Context<Self>) -> Vec<MenuRow> {
        let selected = self.core.has_selection();
        let can_search = self.can_search();
        let can_clear = !self.alternate_screen();
        let can_paste = if self.search_captures_keyboard() {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| !text.is_empty())
        } else if !self.state.accepts_input() {
            false
        } else {
            cx.read_from_clipboard().is_some_and(|item| {
                if item.text().is_some_and(|text| !text.is_empty()) {
                    return true;
                }
                !matches!(
                    self.origin,
                    PaneOrigin::Serial { .. } | PaneOrigin::Telnet { .. }
                ) && item
                    .into_entries()
                    .any(|entry| matches!(entry, gpui::ClipboardEntry::Image(_)))
            })
        };
        let scrolled_back = !self.alternate_screen() && self.core.display_offset() > 0;
        let mut rows = Vec::new();
        if self.menu_link.is_some() {
            rows.push(MenuRow::Context(ContextCommand::OpenLink, true));
            rows.push(MenuRow::Context(ContextCommand::CopyLink, true));
            rows.push(MenuRow::Divider);
        }
        rows.push(MenuRow::Context(ContextCommand::Copy, selected));
        rows.push(MenuRow::Context(ContextCommand::Paste, can_paste));
        rows.push(MenuRow::Context(ContextCommand::SelectAll, true));
        // What needs a selection is offered only while there is one (ADR-1).
        let can_highlight = self.menu_highlight.is_some();
        if selected && (self.ai_enabled || self.notes_enabled || can_highlight) {
            rows.push(MenuRow::Divider);
            if self.ai_enabled {
                rows.push(MenuRow::Context(ContextCommand::AskAi, true));
            }
            if self.notes_enabled {
                rows.push(MenuRow::Context(ContextCommand::SaveToNote, true));
            }
            if can_highlight {
                rows.push(MenuRow::Context(ContextCommand::Highlight, true));
            }
        }
        rows.push(MenuRow::Divider);
        rows.push(MenuRow::Context(ContextCommand::Search, can_search));
        if scrolled_back {
            rows.push(MenuRow::Context(ContextCommand::JumpBottom, true));
        }
        rows.push(MenuRow::Context(ContextCommand::Clear, can_clear));
        rows.push(MenuRow::Divider);
        rows.push(MenuRow::Submenu);
        rows
    }

    /// The commands of the right-click menu's "Split" submenu (ADR-1).
    const SPLIT_COMMANDS: [ContextCommand; 4] = [
        ContextCommand::SplitRight,
        ContextCommand::SplitDown,
        ContextCommand::SplitRightWith,
        ContextCommand::SplitDownWith,
    ];

    /// Whether a trzsz upload can be offered to the program in this terminal: it takes
    /// input and no in-band transfer is under way (R8).
    pub(crate) fn can_send_trzsz(&self) -> bool {
        self.state.accepts_input() && !self.inband.is_engaged()
    }

    /// Waits the submenu's hover delay, then lets the right-click menu's submenu act
    /// on `token` (ADR-6).
    fn after_submenu_delay(&mut self, token: Option<u64>, cx: &mut Context<Self>) {
        let Some(token) = token else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(components::SUBMENU_HOVER_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.menu_submenu.fire(token) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The rows of the pane's own "more" menu - the commands and the divider - in
    /// the order the keyboard walks them (ADR-5, ADR-6): copy, the command blocks,
    /// and the font row's smaller step, its size (which resets it) and its larger
    /// step. The grid size is no row of its own any more: the font size's tooltip
    /// states it.
    fn more_menu_rows(&self) -> Vec<MenuRow> {
        let can_copy = self.core.has_selection();
        let (can_shrink, can_grow) = self.font_steps();
        let font_changed = (self.font_size - self.base_font_size).abs() >= f32::EPSILON;
        vec![
            MenuRow::Tool(ToolCommand::Copy, can_copy),
            MenuRow::Tool(ToolCommand::Mode, true),
            MenuRow::Divider,
            MenuRow::Tool(ToolCommand::FontDecrease, can_shrink),
            MenuRow::Tool(ToolCommand::FontReset, font_changed),
            MenuRow::Tool(ToolCommand::FontIncrease, can_grow),
        ]
    }

    /// The font steps a menu of the window draws with [`Self::font_row`], in its order,
    /// each with whether it can be activated.
    #[must_use]
    pub(crate) fn font_steps_enabled(&self) -> [(FontStep, bool); 3] {
        let (can_shrink, can_grow) = self.font_steps();
        let changed = (self.font_size - self.base_font_size).abs() >= f32::EPSILON;
        [
            (FontStep::Decrease, can_shrink),
            (FontStep::Reset, changed),
            (FontStep::Increase, can_grow),
        ]
    }

    /// Runs one font step, for the keyboard of a menu the window draws: what its click
    /// does. The menu stays open, so a size can be stepped more than once.
    pub(crate) fn run_font_step(&mut self, step: FontStep, cx: &mut Context<Self>) {
        match step {
            FontStep::Decrease => self.step_font_size(false, cx),
            FontStep::Reset => self.reset_font_size(cx),
            FontStep::Increase => self.step_font_size(true, cx),
        }
        cx.notify();
    }

    /// Whether the terminal draws its commands as blocks.
    #[must_use]
    pub(crate) fn command_blocks_on(&self) -> bool {
        self.core.presentation() == TerminalMode::Integrated
    }

    /// Switches this terminal between command blocks and the classic screen.
    pub(crate) fn toggle_command_blocks(&mut self, cx: &mut Context<Self>) {
        self.set_presentation(
            if self.command_blocks_on() {
                TerminalMode::Classic
            } else {
                TerminalMode::Integrated
            },
            cx,
        );
        cx.notify();
    }

    /// Whether a row of the open menu can be activated, per row index.
    fn open_menu_selectable(&self, cx: &mut Context<Self>) -> Vec<bool> {
        let rows = if self.menu.is_some() {
            self.context_menu_rows(cx)
        } else {
            self.more_menu_rows()
        };
        rows.iter()
            .map(|row| match row {
                MenuRow::Context(_, enabled) | MenuRow::Tool(_, enabled) => *enabled,
                MenuRow::Submenu => true,
                MenuRow::Divider => false,
            })
            .collect()
    }

    /// One key while a menu is open (ADR-5). Every key is consumed by the caller;
    /// this moves the cursor, activates or closes.
    fn menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modified =
            keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform;
        if keystroke.key == "escape" && !modified {
            self.close_menus(cx);
            return;
        }
        if modified {
            return;
        }
        // Inside the right-click menu's "Split" submenu the keys are the submenu's:
        // Up and Down walk it, Enter runs its row, Left or Escape go back (ADR-6).
        if self.menu.is_some() && self.menu_submenu.keyboard_inside() {
            if event.is_held && matches!(keystroke.key.as_str(), "enter" | "space") {
                return;
            }
            let rows = Self::SPLIT_COMMANDS;
            match self.menu_submenu.key(keystroke.key.as_str(), rows.len()) {
                components::SubmenuKey::Activate(row) => {
                    if let Some(command) = rows.get(row).copied() {
                        self.run_context_command(command, window, cx);
                    }
                }
                components::SubmenuKey::Moved | components::SubmenuKey::Back => cx.notify(),
                components::SubmenuKey::Ignored => {}
            }
            return;
        }
        let selectable = self.open_menu_selectable(cx);
        let scroll = if self.menu.is_some() {
            self.menu_scroll.clone()
        } else {
            self.more_scroll.clone()
        };
        match keystroke.key.as_str() {
            "up" => {
                self.menu_cursor = step_menu_cursor(self.menu_cursor, &selectable, -1);
            }
            "down" => {
                self.menu_cursor = step_menu_cursor(self.menu_cursor, &selectable, 1);
            }
            "home" => {
                self.menu_cursor = selectable.iter().position(|row| *row);
            }
            "end" => {
                self.menu_cursor = selectable.iter().rposition(|row| *row);
            }
            "right" if self.menu.is_some() => {
                let Some(index) = self.menu_cursor else {
                    return;
                };
                let on_submenu = matches!(
                    self.context_menu_rows(cx).get(index),
                    Some(MenuRow::Submenu)
                );
                if self.menu_submenu.parent_key("right", index, on_submenu) {
                    cx.notify();
                }
                return;
            }
            "enter" | "space" => {
                if event.is_held {
                    return;
                }
                let Some(index) = self.menu_cursor else {
                    return;
                };
                let rows = if self.menu.is_some() {
                    self.context_menu_rows(cx)
                } else {
                    self.more_menu_rows()
                };
                match rows.get(index) {
                    Some(MenuRow::Submenu) => {
                        self.menu_submenu.open_now(index, true);
                        cx.notify();
                    }
                    Some(MenuRow::Context(command, true)) => {
                        let command = *command;
                        self.run_context_command(command, window, cx);
                    }
                    Some(MenuRow::Tool(command, true)) => {
                        let command = *command;
                        self.run_tool_command(command, window, cx);
                    }
                    _ => {}
                }
                return;
            }
            _ => return,
        }
        if let Some(index) = self.menu_cursor {
            // The tools menu draws its three font rows as one line, its last child.
            let child = if self.menu.is_some() {
                index
            } else {
                index.min(TOOL_FONT_CHILD)
            };
            scroll.scroll_to_item(child);
        }
        cx.notify();
    }

    /// Closes both menus of the pane; at most one is ever open, so one call is
    /// enough whichever it is.
    fn close_menus(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.menu_link = None;
        self.more_menu = None;
        self.menu_cursor = None;
        self.menu_submenu.close();
        cx.notify();
    }

    /// Runs a command of the right-click menu, from its click or from the keyboard:
    /// one path, so the two cannot diverge (ADR-5).
    fn run_context_command(
        &mut self,
        command: ContextCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            ContextCommand::OpenLink => {
                if let Some(url) = self.menu_link.clone() {
                    self.close_menus(cx);
                    self.open_link(&url, cx);
                }
            }
            ContextCommand::CopyLink => {
                if let Some(url) = self.menu_link.clone() {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    self.last_copy = Some(url);
                    self.close_menus(cx);
                }
            }
            ContextCommand::Copy => {
                self.copy_selection(cx);
                self.close_menus(cx);
            }
            ContextCommand::Paste => {
                self.close_menus(cx);
                self.paste(window, cx);
            }
            ContextCommand::SelectAll => {
                self.core.select_all();
                self.close_menus(cx);
            }
            ContextCommand::Search => {
                self.close_menus(cx);
                self.toggle_search(window, cx);
            }
            ContextCommand::JumpBottom => {
                self.close_menus(cx);
                self.reveal_input(cx);
            }
            ContextCommand::Clear => {
                self.close_menus(cx);
                self.clear_terminal_and_scrollback(cx);
            }
            ContextCommand::AskAi => {
                let selected = self.core.selection_text();
                self.close_menus(cx);
                if let Some(text) = selected.filter(|text| !text.trim().is_empty()) {
                    cx.emit(PaneRequest::SendSelectionToAi(text));
                }
            }
            ContextCommand::SaveToNote => {
                let selected = self.core.selection_text();
                self.close_menus(cx);
                if let Some(text) = selected.filter(|text| !text.trim().is_empty()) {
                    cx.emit(PaneRequest::SaveSelectionToNote(text));
                }
            }
            ContextCommand::Highlight => {
                let selected = self.menu_highlight.take();
                self.close_menus(cx);
                if let Some(text) = selected {
                    cx.emit(PaneRequest::HighlightSelection(text));
                }
            }
            ContextCommand::SplitRight => {
                self.close_menus(cx);
                cx.emit(PaneRequest::Split(shellune_core::SplitAxis::LeftRight));
            }
            ContextCommand::SplitDown => {
                self.close_menus(cx);
                cx.emit(PaneRequest::Split(shellune_core::SplitAxis::TopBottom));
            }
            ContextCommand::SplitRightWith => {
                self.close_menus(cx);
                cx.emit(PaneRequest::SplitWith(shellune_core::SplitAxis::LeftRight));
            }
            ContextCommand::SplitDownWith => {
                self.close_menus(cx);
                cx.emit(PaneRequest::SplitWith(shellune_core::SplitAxis::TopBottom));
            }
        }
        cx.notify();
    }

    /// Runs a command of the tools menu, from its click or from the keyboard (ADR-5).
    /// The font steps leave the menu open, as their clicks always have, so a size
    /// can be stepped more than once.
    fn run_tool_command(
        &mut self,
        command: ToolCommand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            ToolCommand::Mode => {
                self.more_menu = None;
                self.menu_cursor = None;
                self.toggle_command_blocks(cx);
            }
            ToolCommand::Copy => {
                self.more_menu = None;
                self.menu_cursor = None;
                self.copy_selection(cx);
            }
            ToolCommand::FontDecrease => self.run_font_step(FontStep::Decrease, cx),
            ToolCommand::FontIncrease => self.run_font_step(FontStep::Increase, cx),
            ToolCommand::FontReset => self.run_font_step(FontStep::Reset, cx),
        }
        cx.notify();
    }

    /// Opens the right-click menu at the cursor row, the way the keyboard opens it
    /// (ADR-4): the first enabled command is preselected, so the arrows and Enter
    /// have a defined row from the first frame.
    fn open_context_menu_at_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(bounds) = self.viewport else {
            return;
        };
        let cell = self.cell.sanitized();
        let (row, column) = self
            .core
            .visible_cursor()
            .map(|cursor| (cursor.row, cursor.column))
            .unwrap_or((0, 0));
        let position = point(
            bounds.origin.x + px(column as f32 * cell.width),
            bounds.origin.y + px((row + 1) as f32 * cell.height),
        );
        self.more_menu = None;
        self.menu_link = None;
        self.menu_submenu.close();
        self.menu = Some(position);
        self.note_menu_highlight();
        let rows = self.context_menu_rows(cx);
        self.menu_cursor = rows
            .iter()
            .position(|row| matches!(row, MenuRow::Context(_, true)));
        cx.notify();
    }

    /// Whether this pane's tools are in the session's menu, which the window opens: the
    /// pane carries the session's half of the bar, or would if focus mode did not hide
    /// the bar.
    fn tools_in_session_menu(&self) -> bool {
        self.bar_has_slot.get() || self.workbench_bar_managed.get() || self.focus_mode.get()
    }

    /// The end of the bar, where a "more" menu opened from the keyboard is put.
    pub(crate) fn menu_corner(&self) -> Option<gpui::Point<Pixels>> {
        self.viewport
            .map(|bounds| point(bounds.right(), bounds.bottom()))
    }

    /// Opens this pane's own "more" menu from the keyboard at the bar's end, first
    /// enabled command preselected (ADR-4). Only a pane that does not carry the
    /// session's half of the bar has it; see [`Self::tools_in_session_menu`].
    fn open_tools_menu(&mut self, cx: &mut Context<Self>) {
        let Some(corner) = self.menu_corner() else {
            return;
        };
        self.menu = None;
        self.menu_link = None;
        self.more_menu = Some(corner);
        self.menu_cursor = self
            .more_menu_rows()
            .iter()
            .position(|row| matches!(row, MenuRow::Tool(_, true)));
        cx.notify();
    }

    /// Closes the pane's topmost floating layer, one at a time: a menu first, then
    /// the command blocks' keyboard mode, then the find bar (ADR-5). Returns whether
    /// anything was closed, so the window's Escape handling knows the key is spent
    /// before it would close a banner or a toast underneath.
    pub fn close_topmost_overlay(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        // The inline command card is over everything else of the pane, and its
        // field holds the keyboard: Escape closes it and cancels its request (R3).
        if self.inline_ai_open() {
            self.close_inline_ai(Some(_window), cx);
            return true;
        }
        // An open submenu closes first and leaves its parent menu up (ADR-6).
        if self.menu.is_some() && self.menu_submenu.open_row().is_some() {
            self.menu_submenu.close();
            cx.notify();
            return true;
        }
        if self.menu.is_some() || self.more_menu.is_some() {
            self.close_menus(cx);
            return true;
        }
        if self.blocks_focused {
            // The same one layer the panel's own Escape steps back: an open menu,
            // the detail actions to the rows, the rows past an open detail close it,
            // and only then the grid (ADR-5).
            self.step_blocks_back();
            cx.notify();
            return true;
        }
        if self.block_more_open || self.block_filter_menu_open {
            // A panel menu the pointer opened closes before the find bar does.
            self.block_more_open = false;
            self.block_filter_menu_open = false;
            cx.notify();
            return true;
        }
        if self.search_open {
            self.close_search(_window, cx);
            return true;
        }
        false
    }

    /// Closes what of the command blocks panel the frame just built did not draw (R5).
    ///
    /// The panel's menus are open while their flags say so, and the window's Escape
    /// reads those flags ([`Self::close_topmost_overlay`]). A surface can stop being
    /// drawn without anyone closing it - the alternate screen hides the panel, a wider
    /// panel unfolds the filters into chips, the details' block is gone - and a flag
    /// left set would spend the next Escape on a menu nobody sees instead of handing
    /// it to the program.
    fn forget_undrawn_block_layers(&mut self) {
        let drawn = self.block_menus_drawn.get();
        if self.block_more_open && !drawn.more {
            self.block_more_open = false;
            if matches!(self.blocks_part, BlocksPart::DetailMenu(_)) {
                let details = self
                    .block_details
                    .is_some_and(|id| self.core.command_block_meta(id).is_some());
                self.blocks_part = if details {
                    BlocksPart::Detail(self.detail_actions().len() - 1)
                } else {
                    BlocksPart::Rows
                };
            }
        }
        if self.block_filter_menu_open && !drawn.filters {
            self.block_filter_menu_open = false;
        }
    }

    /// The menu cursor's row, for tests that walk a menu by key.
    #[cfg(test)]
    #[must_use]
    pub fn menu_cursor_for_test(&self) -> Option<usize> {
        self.menu_cursor
    }

    /// Whether the right-click menu is open, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn menu_open_for_test(&self) -> bool {
        self.menu.is_some()
    }

    /// The find bar part the keyboard is on, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn search_part_for_test(&self) -> SearchPart {
        self.search_part
    }

    /// Whether the command blocks panel holds the keyboard, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn blocks_focused_for_test(&self) -> bool {
        self.blocks_focused
    }

    /// Puts the command blocks panel on the keyboard without the walk that leads
    /// there, so the leak-free owner can be tested on a bare pane.
    #[cfg(test)]
    pub fn set_blocks_focused_for_test(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.blocks_focused = focused;
        cx.notify();
    }

    /// The blocks panel section the keyboard is on, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn blocks_part_for_test(&self) -> BlocksPart {
        self.blocks_part
    }

    /// The selected block row, for tests that walk the list by key.
    #[cfg(test)]
    #[must_use]
    pub fn block_row_for_test(&self) -> usize {
        self.block_row
    }

    /// The block whose details are open, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn block_details_for_test(&self) -> Option<CommandBlockId> {
        self.block_details
    }

    /// Rows the virtualized list has built since the counter was last read (R5).
    #[cfg(test)]
    #[must_use]
    pub fn take_block_rows_built_for_test(&self) -> usize {
        self.block_rows_built
            .swap(0, std::sync::atomic::Ordering::Relaxed)
    }

    /// How often the block id list was rebuilt, for the cache test (R5).
    #[cfg(test)]
    #[must_use]
    pub fn listed_ids_searches_for_test(&self) -> usize {
        self.listed_ids_searches.get()
    }

    /// Commands fetched by visible rows since the counter was last read (R5).
    #[cfg(test)]
    #[must_use]
    pub fn take_visible_row_commands_for_test(&self) -> usize {
        self.visible_row_commands.replace(0)
    }

    /// The block panel's vertical scroll offset and overflow, for layout tests.
    #[cfg(test)]
    #[must_use]
    pub fn block_panel_scroll_metrics_for_test(&self) -> (f32, f32) {
        (
            f32::from(self.block_panel_scrolling.panel.offset().y),
            f32::from(self.block_panel_scrolling.panel.max_offset().height),
        )
    }

    /// Rows built so far, without resetting the counter.
    /// The clipboard text the last copy put there, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn last_copy_for_test(&self) -> Option<&str> {
        self.last_copy.as_deref()
    }

    /// Enters the blocks panel's keyboard mode on the filter row (ADR-6). The walk
    /// starts where the current condition is: the filter that is active.
    fn enter_blocks(&mut self, cx: &mut Context<Self>) {
        self.blocks_focused = true;
        self.block_filter_cursor = BLOCK_FILTERS
            .iter()
            .position(|filter| *filter == self.block_filter)
            .unwrap_or(0);
        self.blocks_part = BlocksPart::Filters;
        cx.notify();
    }

    /// Opens a block's details, or closes them when they are open (R2). The details
    /// are the one place a rerun can be started, so the command is read in full
    /// before it is sent again.
    fn toggle_block_details(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        let opening = self.block_details != Some(id);
        self.block_details = if opening { Some(id) } else { None };
        self.block_more_open = false;
        if opening && self.core.command_block(id).is_some() {
            self.scroll_detail_actions_into_view();
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn open_block_details_for_test(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        self.block_details = Some(id);
        cx.notify();
    }

    /// Applies one of the five filters, from its click or from the keyboard.
    fn set_block_filter(&mut self, filter: BlockFilter, cx: &mut Context<Self>) {
        if self.block_filter != filter {
            self.block_filter = filter;
            cx.notify();
        }
    }

    /// Drops the query and the filter so every block is listed again: the one
    /// action the empty state offers (R2).
    fn clear_block_conditions(&mut self, cx: &mut Context<Self>) {
        self.block_filter = BlockFilter::All;
        self.block_filter_cursor = 0;
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_cursor = 0;
            self.search_selection = None;
            self.search_evicted = false;
            self.sync_to_search_field(cx);
            self.refresh_search(false);
        }
        cx.notify();
    }

    /// The detail action or menu command the keyboard is on, activated once: the
    /// same rerun, hand-over, menu or copy its click runs (ADR-6).
    fn activate_detail_action(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.block_details else {
            return;
        };
        match self.blocks_part {
            BlocksPart::Detail(index) => {
                let Some(action) = self.detail_actions().get(index).copied() else {
                    return;
                };
                if action == DetailAction::More {
                    // The keys open the menu onto its first command, so the walk
                    // continues inside it instead of leaving the menu to the pointer.
                    self.block_more_open = true;
                    self.blocks_part = BlocksPart::DetailMenu(0);
                    cx.notify();
                } else {
                    self.run_detail_action(id, action, cx);
                }
            }
            BlocksPart::DetailMenu(index) => {
                if let Some(item) = self.detail_menu_items().get(index).copied() {
                    self.run_detail_menu_item(id, item, cx);
                }
            }
            BlocksPart::Filters | BlocksPart::Rows => {}
        }
    }

    /// The actions standing in the open details, in their drawn and Tab order: run
    /// again, send to the assistant when it is on, and "More" (R5).
    fn detail_actions(&self) -> Vec<DetailAction> {
        let mut actions = vec![DetailAction::Rerun];
        if self.ai_enabled {
            actions.push(DetailAction::AskAi);
            // A failed block also offers the two questions that send at once, unless
            // the failure entry is switched off in the settings (R2).
            if self.failure_hint_enabled
                && self.block_details.is_some_and(|id| {
                    self.core
                        .command_block_meta(id)
                        .is_some_and(|meta| hint_worthy_failure(meta.status).is_some())
                })
            {
                actions.push(DetailAction::Explain);
                actions.push(DetailAction::Fix);
            }
        }
        actions.push(DetailAction::More);
        actions
    }

    /// Copies, optional notes, and editing a completed command, in display order.
    fn detail_menu_items(&self) -> Vec<DetailMenuItem> {
        let mut items = vec![
            DetailMenuItem::CopyCommand,
            DetailMenuItem::CopyOutput,
            DetailMenuItem::CopyBoth,
        ];
        if self.notes_enabled {
            items.push(DetailMenuItem::SaveNote);
        }
        if self.block_details.is_some_and(|id| {
            self.core
                .command_block_meta(id)
                .is_some_and(|meta| meta.status != BlockStatus::Running)
        }) {
            items.push(DetailMenuItem::EditCommand);
        }
        items
    }

    /// Emits a request to open the Built-in AI Assistant with command block `id` attached.
    fn ask_ai_for_block(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        if !self.ai_enabled {
            return;
        }
        let Some(block) = self.core.command_block(id) else {
            return;
        };
        let exit_code = match block.status {
            BlockStatus::Exited(code) => Some(code),
            BlockStatus::Running | BlockStatus::Unknown => None,
        };
        cx.emit(PaneRequest::SendCommandBlockToAi {
            command: block.command,
            output: block.output,
            exit_code,
            cwd: self.core.directory().map(str::to_owned),
        });
    }

    /// Emits a request to attach command block `id` and send the assistant the
    /// question of `intent` at once (R2). The block's own directory goes with it,
    /// falling back to the pane's.
    fn ask_ai_about_block(
        &mut self,
        id: CommandBlockId,
        intent: BlockAiIntent,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let Some(block) = self.core.command_block(id) else {
            return;
        };
        let exit_code = match block.status {
            BlockStatus::Exited(code) => Some(code),
            BlockStatus::Running | BlockStatus::Unknown => None,
        };
        if self.failure_hint.is_some_and(|hint| hint.id == id) {
            self.failure_hint = None;
            cx.notify();
        }
        cx.emit(PaneRequest::AskAiAboutBlock {
            command: block.command,
            output: block.output,
            exit_code,
            cwd: block
                .cwd
                .or_else(|| self.core.directory().map(str::to_owned)),
            intent,
        });
    }

    /// Whether the failure hint asks for its strip: a failed command is waiting, the
    /// assistant and the hint are on, and no full-screen program owns the grid (R2).
    fn failure_hint_wanted(&self) -> bool {
        self.failure_hint.is_some()
            && self.ai_enabled
            && self.failure_hint_enabled
            && !self.alternate_screen()
    }

    /// Whether the failure hint is drawn: it is wanted and the frame gave it the
    /// strip under the grid. A pane too short for the strip keeps its rows, draws no
    /// hint, and leaves Escape to the shell.
    fn failure_hint_shown(&self) -> bool {
        self.failure_hint_wanted() && self.failure_hint_strip.is_some()
    }

    /// The failure hint's height: one control row and its padding.
    fn failure_hint_height(metrics: Metrics) -> f32 {
        f32::from(metrics.hit_target() + metrics.scale(spacing::HALF) * 2.0)
    }

    /// Follows the newest command block for the failure hint (R2): a command that
    /// just ended with a hint-worthy failure raises it, and any other newest block -
    /// the next command starting, or one that succeeded - takes it down.
    ///
    /// Only consulted when a command finished in this batch or a hint is up, so the
    /// running block is not copied on every chunk of ordinary output.
    fn track_failure_hint(&mut self, finished: bool) {
        if !(self.ai_enabled && self.failure_hint_enabled) {
            self.failure_hint = None;
            return;
        }
        if !finished && self.failure_hint.is_none() {
            return;
        }
        let newest = {
            let (_, mut recent) = self.core.recent_command_blocks(1);
            recent.next_back().map(|block| (block.id, block.status))
        };
        match newest {
            Some((id, status)) if finished && hint_worthy_failure(status).is_some() => {
                let code = hint_worthy_failure(status).unwrap_or_default();
                self.failure_hint = Some(FailureHint { id, code });
            }
            Some((id, _)) if self.failure_hint.is_some_and(|hint| hint.id == id) => {}
            _ => self.failure_hint = None,
        }
    }

    /// Closes the failure hint without asking anything (R2).
    fn dismiss_failure_hint(&mut self, cx: &mut Context<Self>) {
        if self.failure_hint.take().is_some() {
            cx.notify();
        }
    }

    /// Turns the failed-command hint on or off, from the AI settings (R2).
    pub fn set_failure_hint_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.failure_hint_enabled != enabled {
            self.failure_hint_enabled = enabled;
            if !enabled {
                self.failure_hint = None;
            }
            cx.notify();
        }
    }

    /// The failed command the hint is about, while the hint is drawn.
    #[cfg(test)]
    pub(crate) fn failure_hint_for_test(&self) -> Option<FailureHint> {
        self.failure_hint.filter(|_| self.failure_hint_shown())
    }

    /// Emits a request to save command block `id` into a new Runbook note draft.
    fn save_block_to_note(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        let Some(block) = self.core.command_block(id) else {
            return;
        };
        let exit_code = match block.status {
            BlockStatus::Exited(code) => Some(code),
            BlockStatus::Running | BlockStatus::Unknown => None,
        };
        cx.emit(PaneRequest::SaveCommandBlockToNote {
            command: block.command,
            output: block.output,
            exit_code,
            cwd: self.core.directory().map(str::to_owned),
        });
    }

    /// Runs one detail action, shared by Enter and by the drawn button so the
    /// keyboard and pointer can never disagree about the same control.
    fn run_detail_action(
        &mut self,
        id: CommandBlockId,
        action: DetailAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            DetailAction::Rerun => self.rerun_block(id, cx),
            DetailAction::AskAi => self.ask_ai_for_block(id, cx),
            DetailAction::Explain => self.ask_ai_about_block(id, BlockAiIntent::Explain, cx),
            DetailAction::Fix => self.ask_ai_about_block(id, BlockAiIntent::Fix, cx),
            DetailAction::More => {
                self.block_more_open = !self.block_more_open;
                cx.notify();
            }
        }
    }

    /// Runs one command of the details' "More" menu and closes the menu, from its
    /// click or from Enter. The keyboard goes back to the "More" button it opened from.
    fn run_detail_menu_item(
        &mut self,
        id: CommandBlockId,
        item: DetailMenuItem,
        cx: &mut Context<Self>,
    ) {
        self.block_more_open = false;
        if matches!(self.blocks_part, BlocksPart::DetailMenu(_)) {
            self.blocks_part = BlocksPart::Detail(self.detail_actions().len() - 1);
        }
        match item {
            DetailMenuItem::CopyCommand => self.copy_block_part(id, CopyPart::Command, cx),
            DetailMenuItem::CopyOutput => self.copy_block_part(id, CopyPart::Output, cx),
            DetailMenuItem::CopyBoth => self.copy_block_part(id, CopyPart::Both, cx),
            DetailMenuItem::SaveNote => self.save_block_to_note(id, cx),
            DetailMenuItem::EditCommand => {
                if self
                    .core
                    .command_block_meta(id)
                    .is_some_and(|meta| meta.status != BlockStatus::Running)
                    && let Some(command) = self.core.command_block_command(id)
                {
                    cx.emit(PaneRequest::EditCommand(command));
                }
            }
        }
        cx.notify();
    }

    /// Brings the detail actions into the height-capped panel. Their one wrapping
    /// row is a direct child of the panel's scroll element, so `scroll_to_item` uses
    /// measured bounds during prepaint rather than a frame callback the keyboard
    /// cannot depend on (ADR-6). With two buttons and "More" the row is short even
    /// where it wraps, so the row as a whole is what is brought into view (R5).
    fn scroll_detail_actions_into_view(&self) {
        // Search bar (when open), header, rows region and detail container come first.
        let action_index = usize::from(self.search_open) + 3;
        self.block_panel_scrolling
            .panel
            .scroll_to_item(action_index);
    }

    /// The sections Tab walks, in order; the detail actions exist only while a
    /// block's details are open (ADR-6).
    fn step_blocks_section(&mut self, forward: bool, cx: &mut Context<Self>) {
        // A tombstone is visible after eviction, but it has no live copy or rerun
        // controls, so it is not a keyboard detail layer.
        let details = self
            .block_details
            .is_some_and(|id| self.core.command_block_meta(id).is_some());
        let sections: &[BlocksPart] = if details {
            &[BlocksPart::Filters, BlocksPart::Rows, BlocksPart::Detail(0)]
        } else {
            &[BlocksPart::Filters, BlocksPart::Rows]
        };
        let at = sections
            .iter()
            .position(|part| {
                matches!(
                    (part, &self.blocks_part),
                    (BlocksPart::Filters, BlocksPart::Filters)
                        | (BlocksPart::Rows, BlocksPart::Rows)
                        | (
                            BlocksPart::Detail(_),
                            BlocksPart::Detail(_) | BlocksPart::DetailMenu(_)
                        )
                )
            })
            .unwrap_or(0);
        let len = sections.len();
        let next = if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        self.blocks_part = sections[next];
        // Leaving a section leaves its menus: a list the keyboard is no longer in
        // must not stay open over the panel.
        self.block_more_open = false;
        self.block_filter_menu_open = false;
        if let BlocksPart::Detail(_) = self.blocks_part {
            // Details open under a height-capped list, and a long command can wrap
            // for several lines in a narrow pane. Entering the actions scrolls the
            // button that owns the ring into the panel instead of putting that ring
            // nowhere the user can see (R4, ADR-6).
            self.scroll_detail_actions_into_view();
        }
        cx.notify();
    }

    /// Escape in the blocks panel: exactly one layer back (ADR-6). An open menu is the
    /// innermost layer and closes first, the keyboard staying on the control that
    /// opened it (R5); then the detail actions go back to the rows, the rows close
    /// an open detail, and the list hands the keyboard back to the grid.
    fn step_blocks_back(&mut self) {
        match self.blocks_part {
            BlocksPart::DetailMenu(_) => {
                self.block_more_open = false;
                self.blocks_part = BlocksPart::Detail(self.detail_actions().len() - 1);
            }
            BlocksPart::Filters if self.block_filter_menu_open => {
                self.block_filter_menu_open = false;
            }
            BlocksPart::Detail(_) if self.block_more_open => self.block_more_open = false,
            BlocksPart::Detail(_) => self.blocks_part = BlocksPart::Rows,
            BlocksPart::Rows if self.block_details.is_some() => {
                self.block_details = None;
                self.block_more_open = false;
            }
            _ => {
                self.blocks_focused = false;
                self.block_more_open = false;
                self.block_filter_menu_open = false;
            }
        }
    }

    /// One key while the command blocks panel holds the keyboard (ADR-6). Every key
    /// is consumed by the caller: the filters, the rows and the detail actions each
    /// answer their own keys, Escape steps back one layer, and nothing is written
    /// to the shell behind the panel.
    fn blocks_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modified =
            keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform;
        if modified {
            return;
        }
        let shift = keystroke.modifiers.shift;
        // Escape steps back exactly one layer: the detail actions to the rows, the
        // rows past an open detail first close it, and the list hands the keyboard
        // back to the grid (ADR-6).
        if keystroke.key == "escape" && !shift {
            self.step_blocks_back();
            cx.notify();
            return;
        }
        self.refresh_listed_ids();
        let rows = self.listed_row_count();
        match self.blocks_part {
            BlocksPart::Filters => match keystroke.key.as_str() {
                "left" | "right" => {
                    let len = BLOCK_FILTERS.len();
                    let at = self.block_filter_cursor.min(len - 1);
                    let next = if keystroke.key == "left" {
                        (at + len - 1) % len
                    } else {
                        (at + 1) % len
                    };
                    self.block_filter_cursor = next;
                    // Moving is choosing: the filter row is a row of radio switches,
                    // not a menu that arms a choice for Enter. The folded drop-down
                    // answers the same keys, so a narrow panel is walked the same way.
                    let filter = BLOCK_FILTERS[next];
                    self.set_block_filter(filter, cx);
                }
                // The open drop-down's list is walked by Up and Down, and Enter takes
                // the filter under the keyboard and closes the list (R5).
                "up" | "down" if self.block_filter_menu_open => {
                    let len = BLOCK_FILTERS.len();
                    let at = self.block_filter_cursor.min(len - 1);
                    self.block_filter_cursor = if keystroke.key == "up" {
                        (at + len - 1) % len
                    } else {
                        (at + 1) % len
                    };
                }
                "enter" | "space" if !event.is_held => {
                    let filter =
                        BLOCK_FILTERS[self.block_filter_cursor.min(BLOCK_FILTERS.len() - 1)];
                    if self.block_filters_folded.get() && !self.block_filter_menu_open {
                        self.block_filter_menu_open = true;
                    } else {
                        self.block_filter_menu_open = false;
                        self.set_block_filter(filter, cx);
                    }
                }
                "down" if rows > 0 => {
                    self.blocks_part = BlocksPart::Rows;
                    self.block_list_scroll
                        .scroll_to_item(self.block_row, gpui::ScrollStrategy::Center);
                }
                "tab" => self.step_blocks_section(!shift, cx),
                _ => {}
            },
            BlocksPart::Rows => match keystroke.key.as_str() {
                "up" | "down" if rows > 0 => {
                    let len = rows;
                    let at = self.block_row.min(len - 1);
                    self.block_row = if keystroke.key == "up" {
                        (at + len - 1) % len
                    } else {
                        (at + 1) % len
                    };
                    self.block_list_scroll
                        .scroll_to_item(self.block_row, gpui::ScrollStrategy::Center);
                }
                "home" if rows > 0 => {
                    self.block_row = 0;
                    self.block_list_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
                }
                "end" if rows > 0 => {
                    self.block_row = rows - 1;
                    self.block_list_scroll
                        .scroll_to_item(rows - 1, gpui::ScrollStrategy::Center);
                }
                "enter" | "space" if !event.is_held => {
                    if let Some(id) = self.selected_block_id() {
                        self.toggle_block_details(id, cx);
                    }
                }
                "tab" => self.step_blocks_section(!shift, cx),
                _ => {}
            },
            BlocksPart::Detail(action) => match keystroke.key.as_str() {
                // Inside the detail actions Tab walks the actions themselves: run
                // again, send to the assistant and "More" (ADR-6, R5).
                "tab" | "left" | "right" => {
                    let forward = if keystroke.key == "tab" {
                        !shift
                    } else {
                        keystroke.key == "right"
                    };
                    let count = self.detail_actions().len();
                    let next = if forward {
                        (action + 1) % count
                    } else {
                        (action + count - 1) % count
                    };
                    self.block_more_open = false;
                    self.blocks_part = BlocksPart::Detail(next);
                    self.scroll_detail_actions_into_view();
                }
                "down" if self.detail_actions().get(action) == Some(&DetailAction::More) => {
                    self.activate_detail_action(cx);
                }
                "enter" | "space" if !event.is_held => {
                    self.activate_detail_action(cx);
                }
                _ => {}
            },
            // Inside the "More" menu the arrows walk its commands, Enter runs one and
            // Tab leaves the menu for the next action (R5).
            BlocksPart::DetailMenu(item) => match keystroke.key.as_str() {
                "up" | "down" => {
                    let count = self.detail_menu_items().len();
                    let next = if keystroke.key == "down" {
                        (item + 1) % count
                    } else {
                        (item + count - 1) % count
                    };
                    self.blocks_part = BlocksPart::DetailMenu(next);
                }
                "home" => self.blocks_part = BlocksPart::DetailMenu(0),
                "end" => {
                    self.blocks_part = BlocksPart::DetailMenu(self.detail_menu_items().len() - 1);
                }
                "enter" | "space" if !event.is_held => {
                    self.activate_detail_action(cx);
                }
                "tab" => {
                    let more = self.detail_actions().len() - 1;
                    let count = self.detail_actions().len();
                    self.block_more_open = false;
                    self.blocks_part =
                        BlocksPart::Detail(if shift { (more + count - 1) % count } else { 0 });
                }
                _ => {}
            },
        }
        cx.notify();
    }

    fn clamp_char_boundary(&self, index: usize) -> usize {
        let mut clamped = index.min(self.search_query.len());
        while clamped > 0 && !self.search_query.is_char_boundary(clamped) {
            clamped -= 1;
        }
        clamped
    }

    fn clamp_search_cursor(&mut self) {
        self.search_cursor = self.clamp_char_boundary(self.search_cursor);
    }

    fn normalized_search_selection(&self) -> Option<Range<usize>> {
        let sel = self.search_selection.as_ref()?;
        let start = self.clamp_char_boundary(sel.start.min(sel.end));
        let end = self.clamp_char_boundary(sel.start.max(sel.end));
        (start < end).then_some(start..end)
    }

    fn take_search_selection(&mut self) -> Option<Range<usize>> {
        let normalized = self.normalized_search_selection();
        self.search_selection = None;
        normalized
    }

    fn prev_search_boundary(&self, cursor: usize) -> usize {
        self.search_query[..cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next_search_boundary(&self, cursor: usize) -> usize {
        self.search_query[cursor..]
            .chars()
            .next()
            .map_or(cursor, |ch| cursor + ch.len_utf8())
    }

    fn prev_search_word_boundary(&self, cursor: usize) -> usize {
        let mut pos = cursor;
        while pos > 0 {
            let prev = self.prev_search_boundary(pos);
            let ch = self.search_query[prev..pos].chars().next().unwrap_or(' ');
            if !ch.is_whitespace() {
                break;
            }
            pos = prev;
        }
        while pos > 0 {
            let prev = self.prev_search_boundary(pos);
            let ch = self.search_query[prev..pos].chars().next().unwrap_or(' ');
            if ch.is_whitespace() {
                break;
            }
            pos = prev;
        }
        pos
    }

    fn next_search_word_boundary(&self, cursor: usize) -> usize {
        let len = self.search_query.len();
        let mut pos = cursor.min(len);
        while pos < len {
            let next = self.next_search_boundary(pos);
            let ch = self.search_query[pos..next].chars().next().unwrap_or(' ');
            if !ch.is_whitespace() {
                break;
            }
            pos = next;
        }
        while pos < len {
            let next = self.next_search_boundary(pos);
            let ch = self.search_query[pos..next].chars().next().unwrap_or(' ');
            if ch.is_whitespace() {
                break;
            }
            pos = next;
        }
        pos
    }

    fn delete_search_backward(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = self.take_search_selection() {
            self.search_query.drain(sel.clone());
            self.search_cursor = sel.start;
            self.refresh_search(true);
            cx.notify();
            return;
        }
        self.clamp_search_cursor();
        if self.search_cursor == 0 {
            return;
        }
        let prev = self.prev_search_boundary(self.search_cursor);
        self.search_query.drain(prev..self.search_cursor);
        self.search_cursor = prev;
        self.refresh_search(true);
        cx.notify();
    }

    fn delete_search_word_backward(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = self.take_search_selection() {
            self.search_query.drain(sel.clone());
            self.search_cursor = sel.start;
            self.refresh_search(true);
            cx.notify();
            return;
        }
        self.clamp_search_cursor();
        if self.search_cursor == 0 {
            return;
        }
        let prev = self.prev_search_word_boundary(self.search_cursor);
        self.search_query.drain(prev..self.search_cursor);
        self.search_cursor = prev;
        self.refresh_search(true);
        cx.notify();
    }

    fn delete_search_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = self.take_search_selection() {
            self.search_query.drain(sel.clone());
            self.search_cursor = sel.start;
            self.refresh_search(true);
            cx.notify();
            return;
        }
        self.clamp_search_cursor();
        if self.search_cursor >= self.search_query.len() {
            return;
        }
        let next = self.next_search_boundary(self.search_cursor);
        self.search_query.drain(self.search_cursor..next);
        self.refresh_search(true);
        cx.notify();
    }

    fn clear_search_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        let total_utf16 = self.search_field.read(cx).text().encode_utf16().count();
        self.search_seed_selected = false;
        self.marked = None;
        self.search_evicted = false;
        if total_utf16 > 0 {
            self.search_field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..total_utf16), "", window, cx);
            });
        }
        self.search_query.clear();
        self.search_cursor = 0;
        self.search_selection = None;
        self.refresh_search(false);
        self.focus_search_query(window, cx);
        cx.notify();
    }

    /// Opens the bar (R1).
    ///
    /// A non-empty selection on the primary screen becomes the query, made one line by
    /// the rule a paste into the bar uses, and is selected so typing replaces it. With
    /// nothing selected the bar opens on the last query and switches of this pane, so
    /// reopening finds the same places again; a new pane starts with an empty query.
    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        self.search_focused = true;
        self.search_part = SearchPart::Query;
        self.search_selection = None;
        self.search_seed_selected = false;
        self.search_evicted = false;
        let selected = if self.can_search() {
            self.core
                .selection_text()
                .map(|text| single_line_query(&text))
                .filter(|query| !query.is_empty())
        } else {
            None
        };
        if let Some(query) = selected {
            self.search_query = query;
            // The current match is the one the selection is on, or the next after it.
            // A selection names a cell column and a hit a byte offset in the line's
            // text; before wide characters the two differ, so the column is converted.
            let start = self
                .core
                .selection_range()
                .map(|range| (range.start.line.0, range.start.column.0));
            let mark = start.map(|(line, column)| {
                let column = self.history_byte_column(line, column);
                SearchMark::Pane(self.core.anchor_search(line, column))
            });
            self.search_mark = mark;
            if !self.search_query.is_empty() {
                self.search_selection = Some(0..self.search_query.len());
                self.search_seed_selected = true;
            }
        }
        self.search_cursor = self.search_query.len();
        // The top row, taken before anything scrolls, so closing puts the reader
        // back on the line they were reading rather than at the bottom of a live
        // shell. The anchor, not the display offset: new output while this row is
        // parked in history grows the offset and would otherwise close lower.
        self.search_scroll = self.core.parked_viewport();
        self.sync_to_search_field(cx);
        self.refresh_search(true);
        self.focus_search_query(window, cx);
        cx.notify();
    }

    /// Closes the bar, restores the scroll position and gives the keyboard back.
    ///
    /// The query and the switches stay with the pane for the next opening; only what
    /// was counted is dropped, so nothing stale is drawn or recounted while the bar is
    /// shut (R1).
    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_search = None;
        self.search_open = false;
        self.search_focused = false;
        self.search_part = SearchPart::Query;
        self.search_selection = None;
        self.marked = None;
        self.search_hits = Vec::new();
        self.search_at = 0;
        self.search_mark = None;
        self.search_error = None;
        self.search_evicted = false;
        self.output_search_pending = false;
        self.search_flush = None;
        match self.search_scroll.take() {
            Some(anchor) => self.scroll_to_offset(self.core.offset_of(anchor)),
            None => self.core.scroll_to_bottom(),
        }
        if self.core.display_offset() == 0 {
            self.unseen_output = false;
        }
        // The terminal is where the keyboard was, and where it goes back to.
        window.focus(&self.focus);
        cx.notify();
    }

    /// Moves the viewport so `offset` lines are above the live screen.
    fn scroll_to_offset(&mut self, offset: usize) {
        let current = i32::try_from(self.core.display_offset()).unwrap_or(i32::MAX);
        let target = i32::try_from(offset).unwrap_or(i32::MAX);
        self.core.scroll(target.saturating_sub(current));
    }

    /// Re-runs the query over the scrollback.
    ///
    /// `reveal` scrolls to the current match. Output that arrives while the bar is
    /// open only recounts, so the numbers stay true without moving the viewport the
    /// reader is looking at.
    fn refresh_search(&mut self, reveal: bool) {
        if self.window_search.is_some() {
            self.invalidate_window_query();
            return;
        }
        // A full-screen program's grid is not this pane's history: nothing on it is
        // scanned. What was counted on the primary screen stays, marked as waiting,
        // and the switch back counts again (R1).
        if self.alternate_screen() {
            self.output_search_pending = self.search_open;
            return;
        }
        self.output_search_pending = false;
        if reveal {
            // The reader moved on: an earlier eviction is no longer news.
            self.search_evicted = false;
        }
        // Resolved after the grid has moved. Comparing the line number saved
        // before a scroll with the numbers after it skips the hit: those numbers
        // are more negative, so the old line now belongs to a later match.
        let (anchor, exact_length) = match self.search_mark {
            Some(SearchMark::Pane(anchor)) => (Some(anchor), None),
            Some(SearchMark::Window { anchor, length }) => {
                (Some(anchor), (!reveal).then_some(length))
            }
            Some(SearchMark::Stale) if !reveal && !self.search_query.is_empty() => return,
            Some(SearchMark::Stale) | None => (None, None),
        };
        let previous = anchor.and_then(|anchor| self.core.search_position(anchor));
        if anchor.is_some() && previous.is_none() && !self.search_query.is_empty() {
            // The row the current match was on left the scrollback.
            self.search_evicted = true;
        }
        self.search_hits = Vec::new();
        self.search_at = 0;
        self.search_error = None;
        if self.search_query.is_empty() {
            self.search_mark = None;
            return;
        }
        match self
            .core
            .search_history_positions(&self.search_query, self.search_options)
        {
            Ok(hits) => {
                // Reflow can invalidate a row-sensitive expression such as ^ERR.
                // Do not replace an explicit jump with a neighbouring result.
                if let Some(length) = exact_length {
                    let exact = previous.and_then(|at| {
                        hits.binary_search_by_key(&at, |hit| (hit.line, hit.column))
                            .ok()
                    });
                    let Some(index) = exact.filter(|&i| hits[i].length == length) else {
                        self.search_mark = Some(SearchMark::Stale);
                        return;
                    };
                    self.search_hits = hits;
                    self.search_at = index;
                    return;
                }
                self.search_hits = hits;
                let Some(last) = self.search_hits.len().checked_sub(1) else {
                    self.search_mark = None;
                    return;
                };
                // A longer query keeps the reader near the hit they were on: the
                // first match at or below that row, or the last one when the query
                // moved past every remaining match.
                self.search_at = match previous {
                    Some((line, column)) => self
                        .search_hits
                        .partition_point(|hit| (hit.line, hit.column) < (line, column))
                        .min(last),
                    None => 0,
                };
                self.note_search_hit();
                if reveal {
                    self.reveal_current();
                }
            }
            // A pattern the engine cannot compile is reported, and the empty list it
            // leaves behind is never drawn as "no matches".
            Err(failure) => {
                self.search_error = Some(failure.reason);
                self.search_mark = None;
            }
        }
    }

    /// Remembers the current hit in its logical line.
    fn note_search_hit(&mut self) {
        self.search_mark = self
            .search_hits
            .get(self.search_at)
            .map(|hit| SearchMark::Pane(self.core.anchor_search(hit.line, hit.column)));
    }

    /// The byte offset in `line`'s text where the cell at `column` starts.
    ///
    /// Hits are byte offsets in the line's search text and a selection is a cell
    /// column; a wide character takes two cells and three bytes, and the blanks a
    /// tab skips over are cells without bytes at all, so the two only agree on
    /// plain ASCII. The core walks the row the way the search text is written and
    /// knows where every column's bytes start, tab-fill blanks included, so the
    /// answer is a lookup rather than a count over the drawn row. A column past
    /// the end of the row is the text's end; a line outside the grid has no text.
    fn history_byte_column(&self, line: i32, column: usize) -> usize {
        let offsets = self.core.line_cell_offsets(line);
        // A selection that starts on the trailing spacer of a wide character still
        // holds that character: alacritty grows the selection text onto it, so the
        // byte column is the character's own start. The spacer's empty range sits
        // past the character's bytes, and so do the empty ranges of tab-fill
        // blanks — those stand for no character and must not move back, which is
        // why only a real spacer steps a column.
        let column = if column > 0 && self.core.wide_char_spacer_at(line, column) {
            column - 1
        } else {
            column
        };
        if let Some(range) = offsets.get(column) {
            range.start
        } else {
            offsets.last().map_or(0, |range| range.end)
        }
    }

    fn reveal_current(&mut self) {
        if let Some(hit) = self.search_hits.get(self.search_at) {
            self.core.reveal_history(hit.line);
        }
    }

    /// Adds text to the query, the way typing or pasting into the bar does.
    /// Opens the find bar with a query, for a capture (R2).
    ///
    /// The bar is the one the keyboard opens; only its query is supplied, so the shot
    /// shows the real bar over the real grid and nothing is searched on a server.
    #[cfg(feature = "ui-capture")]
    pub fn capture_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            self.open_search(window, cx);
        }
        self.append_search_query(text, cx);
    }

    /// Whether the find bar is open with a query, for a capture (R2).
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_search_open(&self) -> bool {
        self.search_open && !self.search_query.is_empty()
    }

    /// Opens the find bar with the regex switch on and a pattern, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_regex_search(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_open {
            self.open_search(window, cx);
        }
        if !self.search_options.regex {
            self.toggle_regex(cx);
        }
        self.append_search_query(text, cx);
    }

    /// How many matches the open find bar counted, for a capture's readiness.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_search_match_count(&self) -> usize {
        self.search_hits.len()
    }

    /// Whether the find bar is reporting an unreadable expression.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_search_error(&self) -> bool {
        self.search_open && self.search_error.is_some()
    }

    /// Opens the details of the first listed command block, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_open_first_block_details(&mut self, cx: &mut Context<Self>) -> bool {
        self.refresh_listed_ids();
        let Some(id) = self
            .listed_ids
            .as_ref()
            .and_then(|cached| cached.rows.as_ref().ok())
            .and_then(|rows| rows.first())
            .map(|row| row.id)
        else {
            return false;
        };
        self.block_details = Some(id);
        // The details scenario is evidence for the copy/rerun actions and the retained
        // output note, not for the top of the list: center the first action in the
        // height-capped panel through the same measured child path the keyboard uses.
        self.scroll_detail_actions_into_view();
        cx.notify();
        true
    }

    /// Puts the details panel at the measured position a reader scrolls to when
    /// checking both the actions and whether output was retained. The first action's
    /// alignment alone stops exactly at the action row, while the omission note is the
    /// first line of the output child just below it; neither is evidence without the
    /// other. This uses the scroll handle's measured children rather than a fixed item
    /// index alignment, and runs only after the capture's first laid-out frame.
    #[cfg(feature = "ui-capture")]
    pub fn capture_reveal_block_details_evidence(&mut self, cx: &mut Context<Self>) -> bool {
        // The search bar (when open), the header, the rows, the details and their one
        // row of actions come before the output.
        let output_index = usize::from(self.search_open) + 4;
        let panel = &self.block_panel_scrolling.panel;
        let Some(output) = panel.bounds_for_item(output_index) else {
            return false;
        };
        let viewport = panel.bounds();
        if viewport.size.height <= px(0.0) {
            return false;
        }
        let reveal = px(self.cell.height * 3.0).min(viewport.size.height);
        let top = viewport.bottom() - reveal;
        panel.set_offset(point(px(0.0), top - output.top()));
        cx.notify();
        true
    }

    /// How many block rows the panel's cached list holds, for a capture's readiness.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_block_row_count(&self) -> usize {
        self.listed_row_count()
    }

    /// Whether a command block's details are open.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_block_details_open(&self) -> bool {
        self.block_details.is_some()
    }

    /// Whether the open block details say part of the output was left out.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_open_block_output_omitted(&self) -> bool {
        self.block_details
            .and_then(|id| self.core.command_block(id))
            .is_some_and(|block| block.output_omitted)
    }

    /// Scrolls back through the grid, for a capture of the return-to-bottom pill.
    #[cfg(feature = "ui-capture")]
    pub fn capture_scroll_back(&mut self, lines: i32, cx: &mut Context<Self>) {
        self.core.scroll(lines);
        cx.notify();
    }

    /// Whether the viewport is parked above the live bottom.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_scrolled_back(&self) -> bool {
        self.core.display_offset() > 0
    }

    /// Whether new output arrived while the viewport was parked above the bottom.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_unseen_output(&self) -> bool {
        self.unseen_output
    }

    /// Opens the terminal's own tools menu, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_open_tools_menu(&mut self, cx: &mut Context<Self>) {
        if self.viewport.is_some() {
            self.open_tools_menu(cx);
            return;
        }
        // A capture installs its state before the first prepaint, so the real button's
        // bounds do not exist yet. The menu itself clamps its card into the window; the
        // fixture only needs the same rows and keyboard cursor, not a measured click.
        self.menu = None;
        self.menu_link = None;
        self.more_menu = Some(point(px(CAPTURE_TOOLS_MENU_X), px(CAPTURE_TOOLS_MENU_Y)));
        self.menu_cursor = self
            .more_menu_rows()
            .iter()
            .position(|row| matches!(row, MenuRow::Tool(_, true)));
        cx.notify();
    }

    /// Whether the terminal's own tools menu is open.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_tools_menu_open(&self) -> bool {
        self.more_menu.is_some()
    }

    fn append_search_query(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if let Some(sel) = self.take_search_selection() {
            self.search_query.drain(sel.clone());
            self.search_cursor = sel.start;
        } else {
            self.clamp_search_cursor();
        }
        self.search_query.insert_str(self.search_cursor, text);
        self.search_cursor += text.len();
        self.sync_to_search_field(cx);
        self.refresh_search(true);
        cx.notify();
    }

    /// Updates whether the enclosing window is in distraction-free focus mode.
    pub fn set_focus_mode(&self, on: bool) {
        self.focus_mode.set(on);
        if on {
            *self.session_slot.borrow_mut() = None;
            self.bar_has_slot.set(false);
        }
    }

    /// Toggles focus mode directly on this pane for isolated unit tests.
    #[cfg(test)]
    pub fn set_focus_mode_for_test(&mut self, on: bool, cx: &mut Context<Self>) {
        self.set_focus_mode(on);
        if on {
            self.more_menu = None;
        }
        cx.notify();
    }

    /// Whether new primary-screen output arrived while parked in scrollback.
    #[cfg(test)]
    #[must_use]
    pub fn unseen_output_for_test(&self) -> bool {
        self.unseen_output
    }

    /// External URLs opened by this pane during a test.
    #[cfg(test)]
    #[must_use]
    pub fn opened_urls_for_test(&self) -> &[String] {
        &self.opened_urls
    }

    /// Currently underlined `Ctrl/⌘`-hovered link URL, if any.
    #[cfg(test)]
    #[must_use]
    pub fn hovered_link_for_test(&self) -> Option<&str> {
        self.hovered_link.as_ref().map(|link| link.url.as_str())
    }

    /// Byte offset of the caret inside the search query, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn search_cursor_for_test(&self) -> usize {
        self.search_cursor
    }

    /// Selected byte range inside the search query, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn search_selection_for_test(&self) -> Option<Range<usize>> {
        self.normalized_search_selection()
    }

    /// Counts the matches again after the grid changed.
    ///
    /// The viewport is left where the reader put it: a search that jumped on every
    /// chunk of output would fight the person reading the screen. Coming back from a
    /// full-screen program is no exception: the reader's parked row is kept and only
    /// the numbers are brought up to date (R1).
    #[cfg(any(test, feature = "ui-capture"))]
    fn recount_after_output(&mut self) {
        if !self.search_open {
            return;
        }
        self.refresh_search(false);
    }

    /// Counts the matches again after the grid was re-wrapped by a resize.
    ///
    /// The viewport stays where the reader put it: a resize changes where the lines
    /// break, not where the person is looking.
    fn recount_after_layout(&mut self) {
        if !self.search_open {
            return;
        }
        self.refresh_search(false);
    }

    fn next_search_hit(&mut self, cx: &mut Context<Self>) {
        self.step_search(1, cx);
    }

    fn previous_search_hit(&mut self, cx: &mut Context<Self>) {
        self.step_search(-1, cx);
    }

    /// Steps through the matches, wrapping at either end.
    fn step_search(&mut self, step: i32, cx: &mut Context<Self>) {
        if self.window_search.is_some() {
            self.step_window_result(step, cx);
            return;
        }
        if matches!(self.search_mark, Some(SearchMark::Stale)) {
            self.refresh_search(true);
            cx.notify();
            if step > 0 {
                return;
            }
        }
        let count = i32::try_from(self.search_hits.len()).unwrap_or(0);
        if count == 0 {
            return;
        }
        let current = i32::try_from(self.search_at).unwrap_or(0);
        let next = (current + step).rem_euclid(count);
        self.search_at = usize::try_from(next).unwrap_or(0);
        self.search_evicted = false;
        self.note_search_hit();
        self.reveal_current();
        cx.notify();
    }

    /// Turns the case switch over and shows the matches it leaves.
    fn toggle_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.search_options.case_sensitive = !self.search_options.case_sensitive;
        self.refresh_search(true);
        cx.notify();
    }

    /// Turns literal text into an expression, or back.
    fn toggle_regex(&mut self, cx: &mut Context<Self>) {
        self.search_options.regex = !self.search_options.regex;
        self.refresh_search(true);
        cx.notify();
    }

    /// The state the find bar draws, for tests that assert what a person sees.
    #[cfg(test)]
    #[must_use]
    pub fn search_state(&self) -> SearchBarState {
        SearchBarState {
            open: self.search_open,
            focused: self.search_focused,
            query: self.search_query.clone(),
            case_sensitive: self.search_options.case_sensitive,
            regex: self.search_options.regex,
            note: self.search_note(),
            blocks: self
                .core
                .search_block_ids(&self.search_query, self.block_filter, self.search_options)
                .map_or(0, |ids| ids.len()),
        }
    }

    /// What the bar says beside the query, which is also what it draws.
    fn search_note(&self) -> SearchNote {
        if let Some(error) = &self.search_error {
            return SearchNote::Invalid(error.clone());
        }
        if self.search_query.is_empty() {
            return SearchNote::Silent;
        }
        if let Some(state) = &self.window_search {
            return state.note();
        }
        if matches!(self.search_mark, Some(SearchMark::Stale)) {
            return SearchNote::Stale;
        }
        let total = self.search_hits.len();
        let position = if total > 0 { self.search_at + 1 } else { 0 };
        if self.output_search_pending {
            return SearchNote::Updating { position, total };
        }
        if self.search_evicted {
            return SearchNote::Evicted { position, total };
        }
        if total > 0 {
            SearchNote::Position { position, total }
        } else {
            SearchNote::Empty
        }
    }

    /// Copies exactly one part of one block to the clipboard (R2).
    ///
    /// Nothing is added or cut: the output part is the retained tail and nothing
    /// else, whether or not earlier output was dropped, because the clipboard is no
    /// place to discover that what looks like the whole output is not.
    fn copy_block_part(&mut self, id: CommandBlockId, part: CopyPart, cx: &mut Context<Self>) {
        let Some(block) = self.core.command_block(id) else {
            return;
        };
        let text = block.copy_part(part);
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.last_copy = Some(text);
        cx.notify();
    }

    fn ensure_font_resolved(&mut self, window: &Window) {
        let global_rev = installed_fonts_cache_rev();
        if self.font_validated && global_rev != 0 && self.font_cache_rev == global_rev {
            return;
        }
        let (installed, rev) = cached_window_installed_fonts(window);
        self.resolved_font = resolve_terminal_font(
            self.style_config.font_family.as_deref(),
            self.style_config.cjk_font_family.as_deref(),
            self.style_config.ligatures,
            &installed,
        );
        self.font_validated = true;
        self.font_cache_rev = rev;
        self.font_revision = self.font_revision.wrapping_add(1);
        self.measured_cell_key = None;
    }

    /// Returns the cached [`gpui::Font`] for [`Self::resolved_font`], rebuilding only
    /// when `font_revision` advances (R13).
    fn gpui_font(&self) -> gpui::Font {
        let mut cache = self.cached_gpui_font.borrow_mut();
        if let Some((rev, font)) = cache.as_ref()
            && *rev == self.font_revision
        {
            return font.clone();
        }
        let font = self.resolved_font.to_gpui_font();
        *cache = Some((self.font_revision, font.clone()));
        font
    }

    /// Recomputes the cell size from the font the window resolved, reusing the cached
    /// measurement when font revision, size, line height, and scale factor are unchanged (R13).
    fn measure_cell(&mut self, window: &Window) -> CellSize {
        self.ensure_font_resolved(window);
        let key = (
            self.font_revision,
            self.font_size.to_bits(),
            self.style_config.line_height.to_bits(),
            window.scale_factor().to_bits(),
        );
        if self.measured_cell_key == Some(key) {
            return self.cell;
        }
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&self.gpui_font());
        let advance = text_system
            .em_advance(font_id, px(self.font_size))
            .unwrap_or_else(|_| px(self.font_size * shellune_terminal::MONOSPACE_ADVANCE_RATIO));
        // A line is a whole number of device pixels tall. At 14px and 150% a line of
        // 17.5 is 26.25 device pixels, every row edge falls inside a pixel, and the
        // rows the layout rounds one by one leave a dark crack between two lines of
        // the same background every few rows.
        let height = device_pixel(
            px(shellune_terminal::line_height_for(
                self.font_size,
                self.style_config.line_height,
            )),
            window.scale_factor(),
        );
        let cell = CellSize {
            width: f32::from(advance),
            height: f32::from(height),
        };
        self.cell = cell;
        self.measured_cell_key = Some(key);
        // Images are measured in these units, so their rows match the text (R4).
        self.core.set_cell_pixels(cell.width, cell.height);
        cell
    }

    /// Applies a measured viewport, resizing the grid and the PTY when it changed.
    /// Returns whether the grid dimensions changed.
    fn apply_viewport(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) -> bool {
        if self.viewport == Some(bounds) {
            return false;
        }
        self.viewport = Some(bounds);
        let before = self.grid;
        self.resize_grid(bounds.size, cx);
        self.grid != before
    }

    fn resize_grid(&mut self, size: Size<Pixels>, cx: &mut Context<Self>) {
        let cell = self.cell.sanitized();
        let grid = grid_for(f32::from(size.width), f32::from(size.height), cell);
        if grid == self.grid {
            return;
        }
        let cells_changed = grid.cols != self.grid.cols || grid.rows != self.grid.rows;
        self.grid = grid;
        self.core.resize(grid);
        if cells_changed {
            // A new width clears the selection; a capture's is laid on the new grid again.
            #[cfg(feature = "ui-capture")]
            {
                self.apply_capture_selection();
                self.apply_capture_hover();
            }
            // A narrower or wider grid re-wraps the primary screen, so rows the find bar
            // counted are split or joined: the count and the places it steps through are
            // counted again, without moving the reader (R1).
            self.recount_after_layout();
        }
        if let Some(source) = self.source.as_mut()
            && let Err(_reason) = source.resize(grid)
        {
            // A PTY that rejects the size keeps its old size; the grid still
            // changes so the user sees what the program wrote at that width.
        }
        cx.notify();
    }

    /// Puts the font back to the size set in the settings.
    pub fn reset_font_size(&mut self, cx: &mut Context<Self>) {
        self.set_font_size(self.base_font_size, cx);
    }

    /// Takes a new size from the settings: it becomes what "reset" goes back to, and
    /// the size the pane is drawn in now.
    pub fn set_base_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.base_font_size = sanitize_font_size(size);
        self.set_font_size(self.base_font_size, cx);
    }

    pub(crate) fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = sanitize_font_size(size);
        if (size - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = size;
        self.measured_cell_key = None;
        self.cell = CellSize::for_font_size_with_line_height(size, self.style_config.line_height);
        self.core.set_cell_pixels(self.cell.width, self.cell.height);
        if let Some(bounds) = self.viewport {
            self.resize_grid(bounds.size, cx);
        }
        cx.notify();
    }

    /// The viewport cell under a window position, as `(row, column)`, and the half
    /// of that cell the position is in.
    ///
    /// A position outside the grid is clamped to it: left of the grid is the first
    /// column's left half, right of it the last column's right half, and above or
    /// below it the first or last row. A drag that leaves the grid, or the window,
    /// keeps selecting to the edge it left by. A position exactly on the middle of a
    /// cell is its left half, as in other terminals.
    fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<((usize, usize), Side)> {
        let bounds = self.viewport?;
        let cell = self.cell.sanitized();
        let cols = self.grid.cols.max(1);
        let rows = self.grid.rows.max(1);
        let x = f32::from(position.x) - f32::from(bounds.origin.x);
        let y = f32::from(position.y) - f32::from(bounds.origin.y);
        let row = if y <= 0.0 {
            0
        } else {
            ((y / cell.height) as usize).min(rows - 1)
        };
        if x <= 0.0 {
            return Some(((row, 0), Side::Left));
        }
        let column = (x / cell.width) as usize;
        if column >= cols {
            return Some(((row, cols - 1), Side::Right));
        }
        let within = x - column as f32 * cell.width;
        let side = if within > cell.width / 2.0 {
            Side::Right
        } else {
            Side::Left
        };
        Some(((row, column), side))
    }

    /// The viewport cell under a window position, for mouse reports.
    fn report_cell_at(&self, position: gpui::Point<Pixels>) -> Option<(usize, usize)> {
        self.cell_at(position).map(|(cell, _side)| cell)
    }

    /// Tells the program about a pointer event, when it asked for the mouse.
    ///
    /// Returns whether the event belongs to the program. Holding Shift keeps the
    /// pointer for the terminal itself, so text can still be selected and copied
    /// inside a program that took the mouse, as in other terminals.
    fn report_mouse(
        &mut self,
        button: TerminalMouseButton,
        action: MouseAction,
        position: gpui::Point<Pixels>,
        modifiers: &gpui::Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let mode = self.core.mode();
        if !mouse_reporting(mode) || modifiers.shift {
            return false;
        }
        let Some((row, column)) = self.report_cell_at(position) else {
            return true;
        };
        if action == MouseAction::Motion {
            if self.last_report_cell == Some((row, column)) {
                return true;
            }
            self.last_report_cell = Some((row, column));
        }
        let held = MouseModifiers {
            shift: false,
            alt: modifiers.alt,
            control: modifiers.control,
        };
        if let Some(bytes) = encode_mouse(button, action, row, column, held, mode) {
            self.write_control_input(&bytes, cx);
        }
        true
    }

    /// Strict cell hit-test inside the measured viewport without clamping outside bounds.
    fn strict_cell_at(&self, position: gpui::Point<Pixels>) -> Option<(usize, usize)> {
        let bounds = self.viewport?;
        if !bounds.contains(&position) {
            return None;
        }
        let cell = self.cell.sanitized();
        let cols = self.grid.cols.max(1);
        let rows = self.grid.rows.max(1);
        let x = f32::from(position.x - bounds.origin.x);
        let y = f32::from(position.y - bounds.origin.y);
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let row = (y / cell.height) as usize;
        let column = (x / cell.width) as usize;
        if row >= rows || column >= cols {
            return None;
        }
        Some((row, column))
    }

    /// The link under `position`: an OSC 8 hyperlink on either screen, else an
    /// openable `http(s)://` address in primary-screen text (R1).
    fn hit_test_link(&self, position: gpui::Point<Pixels>) -> Option<DetectedLink> {
        let (row, column) = self.strict_cell_at(position)?;
        self.core
            .link_at(row, column)
            .filter(|link| link.kind == LinkKind::Osc8 || is_openable_http_url(&link.url))
    }

    /// The file path under `position`, resolved for this pane, with the link that
    /// underlines it (R6).
    ///
    /// A local path counts only when it exists: relative paths start at the
    /// directory the shell reported (OSC 7); without one only absolute and `~`
    /// paths count, since the shell may have moved without saying so. An SSH session's path is a server path
    /// and cannot be checked from here, so it needs to be absolute or to start at a
    /// directory the remote shell reported.
    fn hit_test_path(
        &mut self,
        position: gpui::Point<Pixels>,
    ) -> Option<(DetectedLink, crate::app::path_open::PathOpen)> {
        use crate::app::path_open::{PathOpen, PathTarget, resolve_local, resolve_remote};
        let (row, column) = self.strict_cell_at(position)?;
        let found = self.core.path_link_at(row, column)?;
        let target = match &self.origin {
            PaneOrigin::Local(_) => {
                let home = shellune_storage::home_directory();
                let reported = self
                    .core
                    .directory()
                    .and_then(crate::app::files::local_protocol_to_os);
                let resolved = resolve_local(&found.path, reported.as_deref(), home.as_deref())?;
                let exists = match &self.path_exists_cache {
                    Some((cached, exists)) if *cached == resolved => *exists,
                    _ => {
                        let exists = std::fs::metadata(&resolved).is_ok();
                        self.path_exists_cache = Some((resolved.clone(), exists));
                        exists
                    }
                };
                if !exists {
                    return None;
                }
                PathTarget::Local(resolved)
            }
            PaneOrigin::Remote { .. } => {
                PathTarget::Remote(resolve_remote(&found.path, self.core.directory())?)
            }
            PaneOrigin::Serial { .. } | PaneOrigin::Telnet { .. } => return None,
        };
        let url = match &target {
            PathTarget::Local(path) => path.to_string_lossy().into_owned(),
            PathTarget::Remote(path) => path.clone(),
        };
        let link = DetectedLink {
            row: found.row,
            columns: found.span.clone(),
            url,
            kind: LinkKind::Text,
            spans: vec![(found.row, found.span)],
        };
        Some((
            link,
            PathOpen {
                target,
                line: found.line,
                col: found.col,
            },
        ))
    }

    /// Hands a clicked path to the window, which knows the editor setting and the
    /// session's file view (R6).
    fn open_path(&mut self, open: crate::app::path_open::PathOpen, cx: &mut Context<Self>) {
        use crate::app::path_open::PathTarget;
        match open.target {
            PathTarget::Remote(path) => cx.emit(PaneRequest::RevealRemotePath(path)),
            PathTarget::Local(_) => cx.emit(PaneRequest::OpenLocalPath(open)),
        }
        cx.notify();
    }

    fn link_modifier_active(modifiers: &gpui::Modifiers) -> bool {
        modifiers.number_of_modifiers() == 1 && modifiers.secondary()
    }

    /// Opens a link target, or refuses it and says so (R1).
    ///
    /// Recognized text is always an `http(s)://` address. An OSC 8 target is the
    /// program's choice, so only web, mail and this computer's files are opened; any
    /// other is named in a message and nothing is launched.
    fn open_link(&mut self, url: &str, cx: &mut Context<Self>) -> bool {
        if let Err(refusal) = osc8_target_allowed(url) {
            cx.emit(PaneRequest::LinkRefused(refusal));
            return false;
        }
        #[cfg(test)]
        self.opened_urls.push(url.to_owned());
        cx.open_url(url);
        cx.notify();
        true
    }

    /// Looks the hovered link up again at the last pointer position and modifiers;
    /// returns whether what is hovered changed.
    ///
    /// The hover is in viewport cells, and the text under a still pointer moves when
    /// the history scrolls, output arrives or the grid is resized. Each of those
    /// redraws the pane, and the redraw asks again here, so an underline or a target
    /// is never left on cells that now hold other text (R1).
    fn refresh_hovered_link(&mut self) -> bool {
        #[cfg(feature = "ui-capture")]
        if self.capture_link_hover {
            return false;
        }
        let modifiers = self.last_hover_modifiers;
        // A program's OSC 8 link is shown on plain hover, so its target can be read
        // before anything is opened; recognized text only lights up with the
        // modifier that opens it, as before (R1).
        let modifier_active = Self::link_modifier_active(&modifiers);
        let mut next = if self.drag.is_none() {
            self.last_hover_position.and_then(|pos| {
                if modifier_active {
                    self.hit_test_link(pos)
                } else {
                    let (row, column) = self.strict_cell_at(pos)?;
                    self.core.hyperlink_at(row, column)
                }
            })
        } else {
            None
        };
        // A file path lights up with the same modifier, after the links (R6).
        if next.is_none()
            && modifier_active
            && self.drag.is_none()
            && let Some(pos) = self.last_hover_position
        {
            next = self.hit_test_path(pos).map(|(link, _)| link);
        }
        let armed = next.is_some() && modifier_active;
        if self.hovered_link == next && self.link_armed == armed {
            return false;
        }
        self.hovered_link = next;
        self.link_armed = armed;
        true
    }

    fn update_hovered_link(
        &mut self,
        position: Option<gpui::Point<Pixels>>,
        modifiers: &gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.last_hover_position = position;
        self.last_hover_modifiers = *modifiers;
        if self.refresh_hovered_link() {
            cx.notify();
        }
    }

    fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        self.update_hovered_link(self.last_hover_position, &event.modifiers, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.wake_cursor(cx);
        // A click in the grid dismisses the inline command card (R3).
        self.close_inline_ai(None, cx);
        self.search_focused = false;
        self.search_selection = None;
        self.menu = None;
        self.menu_link = None;
        self.menu_cursor = None;
        self.blocks_focused = false;
        if event.click_count == 1
            && Self::link_modifier_active(&event.modifiers)
            && let Some(link) = self.hit_test_link(event.position)
        {
            self.open_link(&link.url, cx);
            return;
        }
        if event.click_count == 1
            && Self::link_modifier_active(&event.modifiers)
            && let Some((_, open)) = self.hit_test_path(event.position)
        {
            self.open_path(open, cx);
            return;
        }
        if self.report_mouse(
            TerminalMouseButton::Left,
            MouseAction::Press,
            event.position,
            &event.modifiers,
            cx,
        ) {
            self.mouse_held = Some(TerminalMouseButton::Left);
            self.last_report_cell = self.report_cell_at(event.position);
            return;
        }
        let Some(((row, column), side)) = self.cell_at(event.position) else {
            return;
        };
        // A double click selects a word, a triple click the line; Alt (Option on
        // macOS) drags a block, the same columns from every row.
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            count if count >= 3 => SelectionType::Lines,
            _ if event.modifiers.alt => SelectionType::Block,
            _ => SelectionType::Simple,
        };
        let mut drag = SelectionDrag {
            origin: event.position,
            anchor: ((row, column), side),
            anchor_line: Some(self.core.anchor_viewport_row(row)),
            kind,
            started: false,
            pointer: event.position,
        };
        if matches!(kind, SelectionType::Semantic | SelectionType::Lines) {
            // A word or a line is chosen by the click itself.
            self.core.begin_selection(row, column, side, kind);
            drag.started = true;
        } else if event.modifiers.shift && self.core.has_selection() {
            // Shift+click moves the end of the selection to the click, and a drag
            // from there keeps moving it.
            self.core.extend_selection(row, column, side);
            drag.started = true;
        } else if event.modifiers.shift && !mouse_reporting(self.core.mode()) {
            // With nothing selected, Shift+click selects from the cursor to the
            // click. A program that took the mouse places its own cursor, so there
            // Shift only keeps the pointer for the terminal and the drag starts
            // where the button went down, like any other.
            self.core.begin_selection_at_cursor();
            self.core.extend_selection(row, column, side);
            drag.started = true;
        } else {
            // A press only records where it was; the old highlight goes, as the
            // press starts something new.
            self.core.clear_selection();
        }
        self.drag = Some(drag);
        cx.notify();
    }

    /// The middle button pastes, unless the program took the mouse.
    fn on_middle_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        if self.report_mouse(
            TerminalMouseButton::Middle,
            MouseAction::Press,
            event.position,
            &event.modifiers,
            cx,
        ) {
            self.mouse_held = Some(TerminalMouseButton::Middle);
            return;
        }
        self.paste(window, cx);
    }

    /// The right button opens the terminal's menu or pastes (per user setting),
    /// unless the program took the mouse (R7).
    fn on_right_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        if self.report_mouse(
            TerminalMouseButton::Right,
            MouseAction::Press,
            event.position,
            &event.modifiers,
            cx,
        ) {
            self.mouse_held = Some(TerminalMouseButton::Right);
            return;
        }
        if self.style_config.right_click == TerminalRightClick::Paste {
            self.menu = None;
            self.menu_link = None;
            self.menu_cursor = None;
            self.more_menu = None;
            self.paste(window, cx);
            return;
        }
        self.menu_link = self.hit_test_link(event.position).map(|link| link.url);
        self.menu_submenu.close();
        self.menu = Some(event.position);
        self.note_menu_highlight();
        self.menu_cursor = None;
        self.more_menu = None;
        cx.notify();
    }

    /// Ends a press the program was told about.
    fn release_reported(
        &mut self,
        button: TerminalMouseButton,
        event: &MouseUpEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mouse_held != Some(button) {
            return false;
        }
        self.mouse_held = None;
        self.last_report_cell = None;
        // The release is reported even with Shift now held: the program saw the
        // press and must not be left with a button it thinks is down.
        let mut modifiers = event.modifiers;
        modifiers.shift = false;
        self.report_mouse(button, MouseAction::Release, event.position, &modifiers, cx);
        true
    }

    /// Pointer motion over the grid, which a program that took the mouse is told
    /// about. A selection drag follows the pointer through
    /// [`TerminalPane::drag_moved`] instead, wherever in the window it is.
    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.update_hovered_link(Some(event.position), &event.modifiers, cx);
        if self.drag.is_some() {
            return;
        }
        let button = self.mouse_held.unwrap_or(TerminalMouseButton::None);
        self.report_mouse(
            button,
            MouseAction::Motion,
            event.position,
            &event.modifiers,
            cx,
        );
    }

    /// The pointer moved anywhere in the window while a selection drag is held.
    ///
    /// The grid only hears its own hover, so a drag that left the grid, or the
    /// window, would stop following the pointer and never hear the release. The
    /// pane listens at the window instead (see [`TerminalPane::viewport`]) and
    /// does nothing unless a drag is held here.
    fn drag_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.scrollbar_drag {
            if event.pressed_button != Some(MouseButton::Left) {
                self.scrollbar_drag = false;
                cx.notify();
            } else {
                self.scrub_scrollbar(event.position.y, cx);
            }
            return;
        }
        if self.drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The release happened where the window never heard it; the drag ends
            // where the pointer is now.
            self.finish_drag(event.position, cx);
            return;
        }
        self.drag_to(event.position, cx);
        self.start_autoscroll(cx);
    }

    /// The left button came up anywhere in the window while a drag is held.
    fn drag_released(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.scrollbar_drag {
            self.scrollbar_drag = false;
            cx.notify();
            return;
        }
        if self.drag.is_some() {
            self.finish_drag(event.position, cx);
        }
    }

    fn scrub_scrollbar(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let history = self.core.history();
        let Some(bounds) = self.viewport else {
            return;
        };
        let height = f32::from(bounds.size.height);
        if history == 0 || height <= 1.0 {
            return;
        }
        let ratio = ((f32::from(y - bounds.origin.y)) / height).clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let target = ((1.0 - ratio) * history as f32).round() as usize;
        self.scroll_to_offset(target.min(history));
        if self.core.display_offset() == 0 {
            self.unseen_output = false;
        }
        cx.notify();
    }

    /// Moves the end of the drag's selection to a window position, beginning the
    /// selection once the pointer has gone far enough.
    fn drag_to(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(((row, column), side)) = self.cell_at(position) else {
            return;
        };
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        drag.pointer = position;
        if !drag.started {
            let dx = f32::from(position.x - drag.origin.x);
            let dy = f32::from(position.y - drag.origin.y);
            let far = dx * dx + dy * dy > SELECTION_DRAG_THRESHOLD * SELECTION_DRAG_THRESHOLD;
            if !far && (row, column) == drag.anchor.0 {
                return;
            }
            drag.started = true;
            let ((anchor_row, anchor_column), anchor_side) = drag.anchor;
            let anchor_line = drag.anchor_line;
            let kind = drag.kind;
            if let Some(anchor) = anchor_line {
                self.core
                    .begin_selection_at_anchor(anchor, anchor_column, anchor_side, kind);
            } else {
                self.core
                    .begin_selection(anchor_row, anchor_column, anchor_side, kind);
            }
        }
        self.core.extend_selection(row, column, side);
        cx.notify();
    }

    /// Ends the drag at a window position.
    fn finish_drag(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_to(position, cx);
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.started && self.core.has_selection() {
            // Auto-copy on selection release is opt-in (default false, R7) so casual
            // mouse drags never silently overwrite credentials or commands on the clipboard.
            if self.style_config.copy_on_select {
                self.copy_selection(cx);
            }
        } else {
            // A click selected nothing: no one-cell highlight claims it did, and
            // the clipboard keeps what the user put there.
            self.core.clear_selection();
        }
        cx.notify();
    }

    /// Lines one auto-scroll step moves for a pointer at window height `y`:
    /// positive back into the history when it is above the grid, negative
    /// towards the live output when it is below, zero inside. One line per row
    /// height past the edge, rounded up, at most
    /// [`SELECTION_AUTOSCROLL_MAX_LINES`].
    fn autoscroll_lines(&self, y: Pixels) -> i32 {
        let Some(bounds) = self.viewport else {
            return 0;
        };
        let height = self.cell.sanitized().height;
        let above = f32::from(bounds.origin.y - y);
        let below = f32::from(y - bounds.bottom());
        let lines = |distance: f32| {
            ((distance / height).ceil() as usize).clamp(1, SELECTION_AUTOSCROLL_MAX_LINES) as i32
        };
        if above > 0.0 {
            lines(above)
        } else if below > 0.0 {
            -lines(below)
        } else {
            0
        }
    }

    /// Starts scrolling while a selection drag holds the pointer past the top or
    /// bottom edge of the grid.
    fn start_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscrolling {
            return;
        }
        let Some(drag) = self.drag.filter(|drag| drag.started) else {
            return;
        };
        if self.autoscroll_lines(drag.pointer.y) == 0 {
            return;
        }
        self.autoscrolling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(SELECTION_AUTOSCROLL_INTERVAL)
                    .await;
                let keep_going = this.update(cx, |pane, cx| pane.autoscroll_step(cx));
                match keep_going {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// One auto-scroll step: scrolls towards the pointer and extends the
    /// selection to the row now at the edge. Returns whether to keep going.
    fn autoscroll_step(&mut self, cx: &mut Context<Self>) -> bool {
        let pointer = match self.drag {
            Some(drag) if drag.started => drag.pointer,
            _ => {
                self.autoscrolling = false;
                return false;
            }
        };
        let lines = self.autoscroll_lines(pointer.y);
        if lines == 0 {
            self.autoscrolling = false;
            return false;
        }
        self.core.scroll(lines);
        if self.core.display_offset() == 0 {
            self.unseen_output = false;
        }
        self.drag_to(pointer, cx);
        cx.notify();
        true
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if matches!(event.delta, ScrollDelta::Lines(_)) {
            self.scroll_gesture_active = false;
            self.scroll_gesture_pinned = false;
        } else if matches!(event.touch_phase, gpui::TouchPhase::Started) {
            self.scroll_gesture_active = true;
            self.scroll_gesture_pinned = false;
            self.scroll_fraction = 0.0;
            self.scroll_fraction_x = 0.0;
        }
        if self.scroll_gesture_pinned {
            return;
        }
        let cell = self.cell.sanitized();
        let (scrolled_x, scrolled_y) = match event.delta {
            ScrollDelta::Lines(delta) => (delta.x, delta.y),
            ScrollDelta::Pixels(delta) => (
                f32::from(delta.x) / cell.width,
                f32::from(delta.y) / cell.height,
            ),
        };
        let mode = self.core.mode();
        // A program that took the mouse gets both vertical and horizontal wheel
        // events as button presses (64/65 and 66/67).
        if mouse_reporting(mode) && !event.modifiers.shift {
            self.scroll_fraction += scrolled_y;
            let whole_y = self.scroll_fraction.trunc();
            self.scroll_fraction -= whole_y;
            let lines = whole_y as i32;

            self.scroll_fraction_x += scrolled_x;
            let whole_x = self.scroll_fraction_x.trunc();
            self.scroll_fraction_x -= whole_x;
            let cols = whole_x as i32;

            if lines != 0 {
                let button = if lines > 0 {
                    TerminalMouseButton::WheelUp
                } else {
                    TerminalMouseButton::WheelDown
                };
                for _ in 0..lines.unsigned_abs().min(10) {
                    self.report_mouse(
                        button,
                        MouseAction::Press,
                        event.position,
                        &event.modifiers,
                        cx,
                    );
                }
            }
            if cols != 0 {
                let button = if cols > 0 {
                    TerminalMouseButton::WheelLeft
                } else {
                    TerminalMouseButton::WheelRight
                };
                for _ in 0..cols.unsigned_abs().min(10) {
                    self.report_mouse(
                        button,
                        MouseAction::Press,
                        event.position,
                        &event.modifiers,
                        cx,
                    );
                }
            }
            return;
        }
        self.scroll_fraction_x = 0.0;
        // The fraction is kept rather than rounded up: a trackpad sends a gesture as
        // many deltas smaller than a line, and moving a line for each of them would
        // both make the scroll jump and turn the last, near-zero events of a gesture
        // into lines of their own — the view would go on scrolling after the fingers
        // stopped, and climb back out of the bottom it had just reached.
        self.scroll_fraction += scrolled_y;
        let whole = self.scroll_fraction.trunc();
        self.scroll_fraction -= whole;
        let lines = whole as i32;
        if lines == 0 {
            return;
        }
        // A full-screen program that did not gets it as the arrow keys, so `less`,
        // `man` and editors scroll; the history only scrolls on the main screen.
        if self.core.display_offset() == 0
            && let Some(bytes) = encode_alternate_scroll(lines.clamp(-10, 10), mode)
        {
            self.write_control_input(&bytes, cx);
            return;
        }
        let before = self.core.display_offset();
        self.core.scroll(lines);
        // The pointer did not move, the text under it did: what it rests on may now
        // be a link, or no longer be one (R1).
        self.refresh_hovered_link();
        if self.core.display_offset() == 0 {
            self.unseen_output = false;
            if lines < 0 {
                self.scroll_gesture_pinned = self.scroll_gesture_active;
                self.scroll_fraction = 0.0;
            }
        }
        // A scroll the history could not take leaves nothing behind: the next event
        // starts from where the view really is instead of from where a gesture that
        // ran past an end wanted it to be.
        if self.core.display_offset() == before {
            self.scroll_fraction = 0.0;
        }
        cx.notify();
    }

    /// The label, icon, hint and selector a right-click menu command draws with.
    fn context_command_visual(
        &self,
        command: ContextCommand,
    ) -> (&'static str, Icon, Option<String>, &'static str) {
        let strings = self.locale.strings();
        let ux = crate::app::copy::ux_for(self.locale);
        match command {
            ContextCommand::OpenLink => (
                ux.terminal_open_link,
                Icon::Globe,
                None,
                "terminal.menu.open_link",
            ),
            ContextCommand::CopyLink => (
                ux.terminal_copy_link,
                Icon::Copy,
                None,
                "terminal.menu.copy_link",
            ),
            ContextCommand::Copy => (
                strings.field_copy,
                Icon::Copy,
                self.shortcuts.copy.clone(),
                "terminal.menu.copy",
            ),
            ContextCommand::Paste => (
                strings.field_paste,
                Icon::Import,
                self.shortcuts.paste.clone(),
                "terminal.menu.paste",
            ),
            ContextCommand::SelectAll => (
                ux.terminal_select_all,
                Icon::Layers,
                None,
                "terminal.menu.select_all",
            ),
            ContextCommand::Search => (
                strings.terminal_search,
                Icon::Search,
                self.shortcuts.search.clone(),
                "terminal.menu.search",
            ),
            ContextCommand::JumpBottom => (
                ux.terminal_jump_bottom_short,
                Icon::ChevronDown,
                self.shortcuts.jump_bottom.clone(),
                "terminal.menu.jump_bottom",
            ),
            ContextCommand::Clear => (
                ux.terminal_clear_scrollback,
                Icon::Trash,
                None,
                "terminal.menu.clear",
            ),
            ContextCommand::AskAi => (
                crate::app::copy::ai_for(self.locale).terminal_ask_ai,
                Icon::Sparkle,
                None,
                "terminal.menu.ask_ai",
            ),
            ContextCommand::SaveToNote => (
                crate::app::copy::notes_for(self.locale).terminal_save_selection,
                Icon::File,
                None,
                "terminal.menu.save_note",
            ),
            ContextCommand::Highlight => (
                crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(self.locale)
                    .highlights_from_selection,
                Icon::Pencil,
                None,
                "terminal.menu.highlight",
            ),
            ContextCommand::SplitRight => (
                strings.pane_split_right,
                Icon::SplitRight,
                self.shortcuts.split_right.clone(),
                "terminal.menu.split_right",
            ),
            ContextCommand::SplitDown => (
                strings.pane_split_down,
                Icon::SplitDown,
                self.shortcuts.split_down.clone(),
                "terminal.menu.split_down",
            ),
            ContextCommand::SplitRightWith => (
                ux.host_connect_split_right,
                Icon::SplitRight,
                None,
                "terminal.menu.split_right_with",
            ),
            ContextCommand::SplitDownWith => (
                ux.host_connect_split_down,
                Icon::SplitDown,
                None,
                "terminal.menu.split_down_with",
            ),
        }
    }

    /// The right-click menu: link actions, copy/paste, what a selection can be sent to,
    /// search, scrollback clear and the pane splits (ADR-1).
    ///
    /// The rows come from the same list the keyboard walks, so what is drawn and
    /// what the arrows can reach can never disagree, and a click and Enter run one
    /// command path (ADR-5). The hint names the binding in force, like the tooltips
    /// do: a rebound key, or an unbinding that handed the combination back to the
    /// program, is described as it really is (R5).
    fn context_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let position = self.menu?;
        let metrics = theme::metrics();
        let viewport = window.viewport_size();
        let rows = self.context_menu_rows(cx);
        let mut menu = components::menu_card("terminal.menu", metrics)
            .id("terminal.menu.scroll")
            .track_scroll(&self.menu_scroll)
            .max_h(
                (viewport.height - metrics.scale(spacing::LOOSE))
                    .max(metrics.scale(components::MENU_MIN_WIDTH)),
            )
            .overflow_y_scroll();
        for (index, row) in rows.iter().enumerate() {
            match *row {
                MenuRow::Divider => {
                    menu = menu.child(components::menu_divider(metrics));
                }
                MenuRow::Context(command, enabled) => {
                    let (label, icon, shortcut, id) = self.context_command_visual(command);
                    let selected = self.menu_cursor == Some(index);
                    let entry = components::menu_entry_selected(
                        label,
                        id,
                        Some(icon),
                        enabled,
                        false,
                        selected,
                        metrics,
                    )
                    .when_some(shortcut, |item, shortcut| {
                        item.child(
                            components::menu_shortcut(SharedString::from(shortcut), metrics)
                                .debug_selector(move || format!("{id}.shortcut")),
                        )
                    });
                    let entry =
                        entry.on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                            if *hovered {
                                let token = this.menu_submenu.hover_row(index, false);
                                this.after_submenu_delay(token, cx);
                            }
                        }));
                    menu = menu.child(if enabled {
                        entry
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.run_context_command(command, window, cx);
                            }))
                            .into_any_element()
                    } else {
                        entry.into_any_element()
                    });
                }
                MenuRow::Submenu => {
                    let selected =
                        self.menu_cursor == Some(index) && !self.menu_submenu.keyboard_inside();
                    let place = self.menu_split_row.clone();
                    menu = menu.child(
                        components::menu_submenu_entry(
                            crate::app::copy::menus_redesign_ux::menus_redesign_ux_for(self.locale)
                                .split_submenu,
                            "terminal.menu.split",
                            Some(Icon::SplitRight),
                            true,
                            selected,
                            index,
                            &self.menu_submenu,
                            None,
                            true,
                            metrics,
                        )
                        .child(
                            gpui::canvas(
                                move |bounds, _window, _cx| place.set(bounds),
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                            if *hovered {
                                let token = this.menu_submenu.hover_row(index, true);
                                this.after_submenu_delay(token, cx);
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.menu_submenu.open_now(index, false);
                                cx.notify();
                            },
                        )),
                    );
                }
                MenuRow::Tool(..) => {}
            }
        }
        let submenu = self
            .menu_submenu
            .open_row()
            .map(|_| self.context_split_panel(viewport, cx));
        Some(
            gpui::deferred(
                gpui::anchored().position(gpui::Point::default()).child(
                    div()
                        .relative()
                        .w(viewport.width)
                        .h(viewport.height)
                        .child(
                            div()
                                .id("terminal.menu.backdrop")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                                    this.close_menus(cx);
                                })),
                        )
                        .child(
                            gpui::anchored()
                                .position(position)
                                .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .occlude()
                                        .child(components::menu_enter(menu, "terminal.menu.enter")),
                                ),
                        )
                        .children(submenu),
                ),
            )
            .with_priority(3),
        )
    }

    /// The right-click menu's "Split" submenu, beside its row (ADR-6).
    fn context_split_panel(
        &self,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let metrics = theme::metrics();
        let mut panel = components::submenu_card("terminal.menu.split.menu", metrics)
            .id("terminal.menu.split.menu")
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.menu_submenu.hover_submenu();
                    cx.notify();
                }
            }));
        for (row, command) in Self::SPLIT_COMMANDS.into_iter().enumerate() {
            let (label, icon, shortcut, id) = self.context_command_visual(command);
            let selected = self.menu_submenu.highlight() == Some(row);
            let entry = components::menu_entry_selected(
                label,
                id,
                Some(icon),
                true,
                false,
                selected,
                metrics,
            )
            .when_some(shortcut, |item, shortcut| {
                item.child(
                    components::menu_shortcut(SharedString::from(shortcut), metrics)
                        .debug_selector(move || format!("{id}.shortcut")),
                )
            });
            panel = panel.child(entry.on_click(cx.listener(move |this, _event, window, cx| {
                this.run_context_command(command, window, cx);
            })));
        }
        submenu_beside(
            self.menu_split_row.get(),
            viewport,
            panel.into_any_element(),
            metrics,
        )
    }

    /// How wide the bar under the grid was at its last layout - the pane's own width -
    /// when it has been laid out.
    #[must_use]
    pub fn bar_width(&self) -> Option<Pixels> {
        self.bar_room.get().width
    }

    /// Updates the count of trailing controls hidden by the enclosing workbench bottom bar.
    pub(crate) fn set_bar_hidden_controls(&self, hidden: usize) {
        self.unified_bar_hidden.set(hidden);
    }

    /// Hands the pane the banner the window puts above its grid for the next draw:
    /// why the session ended, or that it is coming back (ADR-6), and the first of its
    /// controls, which Tab reaches from a terminal that no longer takes input.
    ///
    /// The banner covers nothing: the grid moves down under it and keeps its last
    /// screen, which can still be scrolled, selected and copied.
    ///
    /// The banner comes in parts stacked in order: its one line, which keeps its height,
    /// and the details it unfolded, which give way first in a short pane.
    pub fn set_status_banner(&self, banner: Vec<gpui::AnyElement>, focus: Option<FocusHandle>) {
        *self.banner_slot.borrow_mut() = Some((banner, focus));
    }

    /// Hands the pane a mark to lay over the top of its grid for the next draw.
    ///
    /// It is drawn inside the frame of the grid, under any banner, so it never covers
    /// the banner's controls; the mark itself keeps out of the strip's mouse (R1).
    pub fn set_corner_mark(&self, mark: gpui::AnyElement) {
        *self.corner_mark.borrow_mut() = Some(mark);
    }

    /// The banner above the grid, when the window handed one in.
    fn status_banner(&self) -> Vec<gpui::AnyElement> {
        let slot = self.banner_slot.borrow_mut().take();
        let (banner, focus) = match slot {
            Some((banner, focus)) => (banner, focus),
            None => (Vec::new(), None),
        };
        *self.banner_focus.borrow_mut() = focus;
        banner
    }

    /// The grid size as the bar's menu states it.
    pub(crate) fn grid_label(&self) -> String {
        format!("{}\u{00D7}{}", self.grid.cols, self.grid.rows)
    }

    /// Records what the bar's layout measured, and draws again when it changed.
    fn apply_bar_room(&mut self, room: BarRoom, cx: &mut Context<Self>) {
        let old = self.bar_room.get();
        let close = |a: Option<Pixels>, b: Option<Pixels>| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() < px(LAYOUT_SLACK),
            (None, None) => true,
            _ => false,
        };
        let near = |a: Pixels, b: Pixels| (a - b).abs() < px(LAYOUT_SLACK);
        if close(old.width, room.width)
            && near(old.controls, room.controls)
            && near(old.pinned, room.pinned)
            && old.clipped == room.clipped
            && old.hidden == room.hidden
        {
            self.bar_room.set(room);
            return;
        }
        self.bar_room.set(room);
        // Measured while the window draws, where a notification is not taken: the
        // pane asks for its next draw once this one is done.
        let pane = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = pane.update(cx, |_pane, cx| cx.notify());
        });
    }

    /// The serial line own row above the bar (R21).
    ///
    /// It names the device and the settings it was opened with, carries the two send
    /// habits, and - while the session is not live - says why, what the port list holds
    /// and offers the refresh. Everything it states comes from what really happened: a
    /// list that could not be read is never drawn as "no ports", and a saved device that
    /// is absent is named as absent rather than quietly replaced by whatever else is
    /// attached.
    fn serial_strip(
        &self,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let serial = self.serial.as_ref()?;
        let strings = self.locale.strings();
        let live = self.state.accepts_input();
        let muted = theme::swatch(shell_palette::TEXT_MUTED);
        let echo_on = serial.echo();
        let echo = if echo_on {
            strings.serial_echo_on
        } else {
            strings.serial_echo_off
        };
        let device_summary = format!("{} \u{00B7} {}", serial.device(), serial.settings());
        let current_baud = serial.current_baud();
        let baud_picker_open = serial.baud_picker_open();
        let pending_baud = serial.pending_baud();
        let baud_label = current_baud.map_or_else(
            || serial.settings().to_owned(),
            |baud| format!("{baud} bps \u{25BE}"),
        );
        let baud_tooltip = if self.locale == crate::app::copy::Locale::Chinese {
            "切换波特率（需先释放并重新打开串口）"
        } else {
            "Switch baud rate (releases and reopens port)"
        };
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .pl(metrics.scale(spacing::BASE - 2.0))
            .pr(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HALF))
            .text_size(metrics.caption_size())
            .text_color(muted)
            // Keep the connection control reachable on the first line even
            // when a nested split leaves room for only one row.
            .when(live, |row| {
                row.child(
                    components::compact_button(
                        strings.serial_disconnect,
                        components::Variant::Ghost,
                        metrics,
                    )
                    .h(metrics.hit_target())
                    .px(metrics.scale(spacing::TIGHT))
                    .id("serial.disconnect")
                    .debug_selector(|| "serial.disconnect".to_owned())
                    .tooltip(components::tooltip(SharedString::from(
                        strings.serial_disconnect,
                    )))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.disconnect_serial(cx);
                    })),
                )
            })
            .when(!live, |row| {
                row.child(
                    components::icon_label_button(
                        Icon::Refresh,
                        strings.serial_reconnect,
                        components::Variant::Secondary,
                        metrics,
                    )
                    .h(metrics.hit_target())
                    .px(metrics.scale(spacing::TIGHT))
                    .id("serial.reconnect")
                    .debug_selector(|| "serial.reconnect".to_owned())
                    .tooltip(components::tooltip(SharedString::from(
                        strings.serial_reconnect,
                    )))
                    .on_click(cx.listener(|_this, _event, _window, cx| {
                        cx.emit(PaneRequest::SerialReconnect(None));
                    })),
                )
            })
            .child(
                div()
                    .id("serial.device.label")
                    .min_w_0()
                    .truncate()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(px(spacing::HALF))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(shell_palette::SURFACE))
                    .border_1()
                    .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.75))
                    .font_family(monospace_family())
                    .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(SharedString::from(
                        device_summary.clone(),
                    )))
                    .debug_selector(|| "serial.device".to_owned())
                    .child(SharedString::from(device_summary)),
            )
            .child(
                components::compact_button(
                    baud_label,
                    if baud_picker_open || pending_baud.is_some() {
                        components::Variant::Secondary
                    } else {
                        components::Variant::Ghost
                    },
                    metrics,
                )
                .h(metrics.hit_target())
                .px(metrics.scale(spacing::TIGHT))
                .font_family(monospace_family())
                .id("serial.baud")
                .debug_selector(|| "serial.baud".to_owned())
                .tooltip(components::tooltip(baud_tooltip))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(serial) = this.serial.as_mut() {
                        serial.toggle_baud_picker();
                        cx.notify();
                    }
                })),
            )
            .child(components::divider_vertical(metrics))
            // The two send habits and the refresh are the toolbar's own quiet buttons,
            // so they answer the pointer like every other control of the bar (R6).
            .child(
                components::compact_button(
                    format!("{} {echo}", strings.serial_echo),
                    if echo_on {
                        components::Variant::Secondary
                    } else {
                        components::Variant::Ghost
                    },
                    metrics,
                )
                .h(metrics.hit_target())
                .px(metrics.scale(spacing::TIGHT))
                .id("serial.echo")
                .debug_selector(|| "serial.echo".to_owned())
                .tooltip(components::tooltip(SharedString::from(format!(
                    "{}: {echo}",
                    strings.serial_echo
                ))))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    let next = this.serial.as_ref().is_none_or(|serial| !serial.echo());
                    this.set_serial_echo(next, cx);
                })),
            )
            .child(
                components::compact_button(
                    format!(
                        "{} {}",
                        strings.serial_newline,
                        serial.format().localized_label(self.locale)
                    ),
                    components::Variant::Ghost,
                    metrics,
                )
                .h(metrics.hit_target())
                .px(metrics.scale(spacing::TIGHT))
                .id("serial.newline")
                .debug_selector(|| "serial.newline".to_owned())
                .tooltip(components::tooltip(SharedString::from(format!(
                    "{}: {} ({} / CR / LF / CRLF)",
                    strings.serial_newline,
                    serial.format().localized_label(self.locale),
                    strings.serial_newline_as_typed,
                ))))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    let Some(current) = this.serial.as_ref().map(SerialPane::format) else {
                        return;
                    };
                    // The ladder is the whole catalogue in one order, so pressing the
                    // control always reaches every choice and ends where it started.
                    let all = NewlineFormat::ALL;
                    let index = all
                        .iter()
                        .position(|format| *format == current)
                        .unwrap_or(0);
                    let next = all[(index + 1) % all.len()];
                    this.set_serial_format(next, cx);
                })),
            )
            .when(live, |row| {
                let dtr_on = serial.dtr();
                let rts_on = serial.rts();
                let hw_flow = serial.hardware_flow();
                let dtr_state = if dtr_on {
                    strings.serial_signal_high
                } else {
                    strings.serial_signal_low
                };
                let rts_state = if rts_on {
                    strings.serial_signal_high
                } else {
                    strings.serial_signal_low
                };
                let dtr_tooltip =
                    crate::app::copy::fill(strings.serial_dtr_tooltip, &[("state", dtr_state)]);
                let rts_tooltip = if hw_flow {
                    strings.serial_rts_hw_flow_tooltip.to_owned()
                } else {
                    crate::app::copy::fill(strings.serial_rts_tooltip, &[("state", rts_state)])
                };
                let modem_status = serial.modem_status();
                let state_word = |on: bool| {
                    if on {
                        strings.serial_signal_high
                    } else {
                        strings.serial_signal_low
                    }
                };
                let modem_tooltip = match modem_status {
                    Some(status) => crate::app::copy::fill(
                        strings.serial_modem_status_tooltip,
                        &[
                            ("cts", state_word(status.cts)),
                            ("dsr", state_word(status.dsr)),
                            ("dcd", state_word(status.dcd)),
                            ("ri", state_word(status.ri)),
                        ],
                    ),
                    None => strings.serial_modem_status_unavailable.to_owned(),
                };
                let mut modem_group = div()
                    .id("serial.modem")
                    .debug_selector(|| "serial.modem".to_owned())
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .cursor_pointer()
                    .tooltip(components::tooltip(SharedString::from(modem_tooltip)))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.refresh_serial_modem_status(cx);
                    }));
                for (label, selector, active) in [
                    ("CTS", "serial.modem.cts", modem_status.map(|s| s.cts)),
                    ("DSR", "serial.modem.dsr", modem_status.map(|s| s.dsr)),
                    ("DCD", "serial.modem.dcd", modem_status.map(|s| s.dcd)),
                    ("RI", "serial.modem.ri", modem_status.map(|s| s.ri)),
                ] {
                    let badge = div()
                        .px(metrics.scale(spacing::HAIRLINE))
                        .py(px(spacing::HALF))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .font_family(monospace_family())
                        .debug_selector(move || selector.to_owned())
                        .child(SharedString::from(label));
                    let badge = match active {
                        Some(true) => badge
                            .bg(theme::swatch(Tone::Positive.tint()))
                            .border_color(theme::faded(Tone::Positive.text(), 0.35))
                            .text_color(Tone::Positive.text()),
                        Some(false) => badge
                            .bg(theme::swatch(shell_palette::SURFACE))
                            .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.7))
                            .text_color(muted),
                        None => badge
                            .bg(theme::swatch(shell_palette::SURFACE))
                            .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.4))
                            .text_color(theme::faded(muted, 0.55)),
                    };
                    modem_group = modem_group.child(badge);
                }

                row.child(components::divider_vertical(metrics))
                    .child(
                        components::compact_button(
                            "DTR",
                            if dtr_on {
                                components::Variant::Secondary
                            } else {
                                components::Variant::Ghost
                            },
                            metrics,
                        )
                        .h(metrics.hit_target())
                        .px(metrics.scale(spacing::TIGHT))
                        .id("serial.dtr")
                        .debug_selector(|| "serial.dtr".to_owned())
                        .tooltip(components::tooltip(SharedString::from(dtr_tooltip)))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.toggle_serial_dtr(cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            "RTS",
                            if !hw_flow && rts_on {
                                components::Variant::Secondary
                            } else {
                                components::Variant::Ghost
                            },
                            metrics,
                        )
                        .h(metrics.hit_target())
                        .px(metrics.scale(spacing::TIGHT))
                        .id("serial.rts")
                        .debug_selector(|| "serial.rts".to_owned())
                        .tooltip(components::tooltip(SharedString::from(rts_tooltip)))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.toggle_serial_rts(cx);
                            },
                        )),
                    )
                    .child(modem_group)
                    .child(components::divider_vertical(metrics))
                    .child(
                        components::compact_button(
                            strings.serial_send_break,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .h(metrics.hit_target())
                        .px(metrics.scale(spacing::TIGHT))
                        .id("serial.break")
                        .debug_selector(|| "serial.break".to_owned())
                        .tooltip(components::tooltip(SharedString::from(
                            strings.serial_send_break,
                        )))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.send_serial_break(cx);
                            },
                        )),
                    )
            })
            .when(!live, |row| {
                row.child(components::divider_vertical(metrics)).child(
                    components::compact_button(
                        strings.serial_ports_refresh,
                        components::Variant::Ghost,
                        metrics,
                    )
                    .h(metrics.hit_target())
                    .px(metrics.scale(spacing::TIGHT))
                    .id("serial.ports.refresh")
                    .debug_selector(|| "serial.ports.refresh".to_owned())
                    .tooltip(components::tooltip(SharedString::from(
                        strings.serial_ports_refresh,
                    )))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.refresh_serial_ports(cx);
                    })),
                )
            })
            .when_some(serial.note().map(str::to_owned), |row, note| {
                let tone = serial.note_tone();
                const SERIAL_NOTE_MAX_WIDTH: f32 = 420.0;
                const SERIAL_NOTE_DISMISS_SIZE: f32 = 18.0;
                // Severity-graded dismissible pill: Warning for overflow/incomplete,
                // Danger for port errors or held drivers.
                row.child(
                    div()
                        .id("serial.note.pill")
                        .debug_selector(|| "serial.note".to_owned())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(px(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .bg(theme::swatch(tone.tint()))
                        .border_1()
                        .border_color(theme::faded(tone.text(), 0.35))
                        .text_color(tone.text())
                        .min_w_0()
                        .max_w(metrics.scale(SERIAL_NOTE_MAX_WIDTH))
                        .tooltip(components::tooltip(SharedString::from(note.clone())))
                        .child(
                            div()
                                .id("serial.note.text")
                                .min_w_0()
                                .truncate()
                                .child(SharedString::from(note)),
                        )
                        .child(
                            components::icon_only_button(Icon::Close, metrics)
                                .h(metrics.scale(SERIAL_NOTE_DISMISS_SIZE))
                                .w(metrics.scale(SERIAL_NOTE_DISMISS_SIZE))
                                .id("serial.note.dismiss")
                                .debug_selector(|| "serial.note.dismiss".to_owned())
                                .tooltip(components::tooltip(SharedString::from(
                                    strings.serial_note_dismiss,
                                )))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.dismiss_serial_note(cx);
                                })),
                        ),
                )
            });

        let ports_text = if !live {
            ports_line(serial, self.locale)
        } else {
            String::new()
        };
        let detected_ports = if !live { serial.ports().ports() } else { &[] };
        let ports_row =
            (!live && (!ports_text.is_empty() || !detected_ports.is_empty())).then(|| {
                let missing_saved =
                    crate::app::serial::DeviceChoice::of(serial.ports(), serial.device())
                        == crate::app::serial::DeviceChoice::Missing;
                let mut sub = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::NARROW))
                    .pl(metrics.scale(spacing::BASE - 2.0))
                    .pr(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HALF))
                    .border_t_1()
                    .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.5))
                    .text_size(metrics.caption_size())
                    .text_color(if missing_saved {
                        Tone::Warning.text()
                    } else {
                        muted
                    });
                if !ports_text.is_empty() {
                    sub = sub.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| "serial.ports".to_owned())
                            .child(SharedString::from(ports_text)),
                    );
                }
                for (index, port) in detected_ports.iter().enumerate() {
                    let path = port.path().to_owned();
                    let label = port.name().to_owned();
                    let hint = crate::app::copy::fill(
                        strings.serial_switch_port_hint,
                        &[("port", &label)],
                    );
                    let selector = format!("serial.port.{index}");
                    const SERIAL_PORT_CHIP_HEIGHT: f32 = 24.0;
                    sub = sub.child(
                        components::icon_label_button(
                            Icon::Plug,
                            label,
                            components::Variant::Secondary,
                            metrics,
                        )
                        .h(metrics.scale(SERIAL_PORT_CHIP_HEIGHT))
                        .px(metrics.scale(spacing::TIGHT))
                        .font_family(monospace_family())
                        .text_size(metrics.caption_size())
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .tooltip(components::tooltip(SharedString::from(hint)))
                        .on_click(cx.listener(
                            move |_this, _event, _window, cx| {
                                cx.emit(PaneRequest::SerialReconnect(Some(path.clone())));
                            },
                        )),
                    );
                }
                sub
            });

        let baud_row = (baud_picker_open || pending_baud.is_some()).then(|| {
            const QUICK_BAUDS: &[u32] = &[
                9_600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600,
            ];
            let mut sub = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .pl(metrics.scale(spacing::BASE - 2.0))
                .pr(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .border_t_1()
                .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.5))
                .text_size(metrics.caption_size())
                .debug_selector(|| "serial.baud.row".to_owned());
            if let Some(target_baud) = pending_baud {
                let prompt = if self.locale == crate::app::copy::Locale::Chinese {
                    format!("将波特率切换为 {target_baud} bps 并重新打开串口？")
                } else {
                    format!("Switch baud rate to {target_baud} bps and reopen the port?")
                };
                let confirm_label = if self.locale == crate::app::copy::Locale::Chinese {
                    "确认切换"
                } else {
                    "Switch & Reopen"
                };
                let cancel_label = if self.locale == crate::app::copy::Locale::Chinese {
                    "取消"
                } else {
                    "Cancel"
                };
                sub = sub
                    .child(
                        div()
                            .text_color(Tone::Warning.text())
                            .child(SharedString::from(prompt)),
                    )
                    .child(
                        components::compact_button(
                            confirm_label,
                            components::Variant::Primary,
                            metrics,
                        )
                        .id("serial.baud.confirm")
                        .debug_selector(|| "serial.baud.confirm".to_owned())
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                if let Some(serial) = this.serial.as_mut() {
                                    serial.set_pending_baud(None);
                                    if serial.baud_picker_open() {
                                        serial.toggle_baud_picker();
                                    }
                                }
                                cx.emit(PaneRequest::SerialSwitchBaud(target_baud));
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            cancel_label,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .id("serial.baud.cancel")
                        .debug_selector(|| "serial.baud.cancel".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                if let Some(serial) = this.serial.as_mut() {
                                    serial.set_pending_baud(None);
                                }
                                cx.notify();
                            },
                        )),
                    );
            } else {
                for &rate in QUICK_BAUDS {
                    let selected = current_baud == Some(rate);
                    let selector = format!("serial.baud.{rate}");
                    sub = sub.child(
                        components::compact_button(
                            rate.to_string(),
                            if selected {
                                components::Variant::Secondary
                            } else {
                                components::Variant::Ghost
                            },
                            metrics,
                        )
                        .font_family(monospace_family())
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                if let Some(serial) = this.serial.as_mut() {
                                    if serial.current_baud() == Some(rate) {
                                        serial.toggle_baud_picker();
                                    } else {
                                        serial.set_pending_baud(Some(rate));
                                    }
                                }
                                cx.notify();
                            },
                        )),
                    );
                }
            }
            sub
        });

        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .id("serial.strip")
                .max_h(gpui::relative(0.6))
                .overflow_y_scroll()
                .debug_selector(|| "serial.strip".to_owned())
                .bg(theme::swatch(shell_palette::CHROME))
                .border_t_1()
                .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.8))
                .child(row.flex_none())
                .children(baud_row.map(|row| row.flex_none()))
                .children(ports_row.map(|row| row.flex_none())),
        )
    }
    /// The status line under the grid, 28 high (R3, ADR-7).
    ///
    /// Its frame is [`session_bar_style`], shared with the session bar drawn on its own
    /// when no terminal is on screen.
    ///
    /// The left group is where the session is: its mark and target and, once the
    /// program stopped, how it stopped; it is cut with an ellipsis before anything else
    /// gives way. The middle group is what the window hands in for the session - a
    /// reconnect, a save or a close that is waiting, the files switch, the AI/Notes
    /// sidebar toggle, the monitor toggle - then the session's menu, so the bar always
    /// reads files, sidebar, monitor, more; finding and splitting are in the right-click
    /// menu, the palette and their shortcuts (ADR-1). A pane that does not carry the
    /// session's half keeps search and its own "more" menu at the right instead.
    ///
    /// A live process needs no badge: the session's half states the connection, so the
    /// state is only spelled out once the program stopped, in the tone of how it
    /// stopped.
    fn bar(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let slot = self.session_slot.borrow_mut().take();
        let (slot_left, slot_controls, slot_pinned) = match slot {
            Some(slot) => (Some(slot.left), slot.controls, slot.pinned),
            None => (None, Vec::new(), Vec::new()),
        };
        let has_controls = !slot_controls.is_empty();
        let has_slot = slot_left.is_some();
        self.bar_has_slot.set(has_slot);
        let live = self.state.accepts_input();
        let tone = if live {
            Tone::Positive
        } else {
            match self.state.failure() {
                Some(failure) => Tone::for_failure(&failure),
                None => Tone::Neutral,
            }
        };
        let muted = theme::swatch(shell_palette::TEXT_MUTED);
        // The bar's children are the three groups and, last, a box of the bar's own
        // size; the middle group holds the session's controls at their natural width and
        // the session's menu.
        let weak = cx.entity().downgrade();
        let measure_bar = move |bounds: Vec<Bounds<Pixels>>, _window: &mut Window, cx: &mut App| {
            let Some(frame) = bounds.get(3) else {
                return;
            };
            let width = frame.size.width;
            let _ = weak.update(cx, |pane, cx| {
                let room = BarRoom {
                    width: Some(width),
                    ..pane.bar_room.get()
                };
                pane.apply_bar_room(room, cx);
            });
        };
        let weak = cx.entity().downgrade();
        let middle_gap = metrics.scale(spacing::HALF);
        // Every control keeps its own width whether or not it fits, so their sum is the
        // natural width however much of it is shown.
        let natural = move |bounds: &[Bounds<Pixels>]| {
            let gaps = middle_gap * bounds.len().saturating_sub(1) as f32;
            bounds
                .iter()
                .fold(gaps, |sum, child| sum + child.size.width)
        };
        // A control that does not fit wraps onto the line under the bar's one line;
        // the line is the pointer target's height, so half of it tells the two apart
        // whatever the controls' own heights are.
        let line = metrics.hit_target();
        let measure_controls =
            move |bounds: Vec<Bounds<Pixels>>, _window: &mut Window, cx: &mut App| {
                let controls = natural(&bounds);
                let top = bounds
                    .iter()
                    .map(|child| child.origin.y)
                    .fold(None, |top: Option<Pixels>, y| {
                        Some(top.map_or(y, |top| top.min(y)))
                    });
                let wrapped = top.map_or(0, |top| {
                    bounds
                        .iter()
                        .filter(|child| child.origin.y > top + line / 2.0)
                        .count()
                });
                let _ = weak.update(cx, |pane, cx| {
                    let room = BarRoom {
                        controls,
                        wrapped,
                        count: bounds.len(),
                        first_right: bounds.first().map(|first| first.right()),
                        ..pane.bar_room.get()
                    };
                    pane.apply_bar_room(room, cx);
                });
            };
        let weak = cx.entity().downgrade();
        let measure_middle =
            move |bounds: Vec<Bounds<Pixels>>, _window: &mut Window, cx: &mut App| {
                let pinned = if has_controls {
                    bounds.get(1..).unwrap_or_default()
                } else {
                    &bounds[..]
                };
                let pinned = natural(pinned);
                let group = has_controls.then(|| bounds.first().copied()).flatten();
                let _ = weak.update(cx, |pane, cx| {
                    let previous = pane.bar_room.get();
                    let room = match group {
                        // The controls were measured in this frame, just before.
                        Some(group) => {
                            let clipped = previous
                                .first_right
                                .is_some_and(|right| right > group.right() + px(LAYOUT_SLACK));
                            BarRoom {
                                pinned,
                                clipped,
                                hidden: if clipped {
                                    previous.count
                                } else {
                                    previous.wrapped
                                },
                                ..previous
                            }
                        }
                        None => BarRoom {
                            pinned,
                            controls: px(0.0),
                            wrapped: 0,
                            count: 0,
                            first_right: None,
                            clipped: false,
                            hidden: 0,
                            ..previous
                        },
                    };
                    pane.apply_bar_room(room, cx);
                });
            };

        let left = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            // Where the session is keeps at least its mark and its kind: in a pane too
            // narrow for everything, the session's controls give way before it.
            .min_w(if has_slot {
                let least = metrics.scale(SESSION_SLOT_MIN_WIDTH);
                self.bar_room
                    .get()
                    .width
                    .map_or(least, |bar| least.min(bar * SESSION_SLOT_MIN_SHARE))
            } else {
                px(0.0)
            })
            .flex_1()
            .overflow_hidden()
            .debug_selector(|| "terminal.bar.left".to_owned())
            .children(slot_left)
            // A pane without the session's half names the program and its stopped state
            // here; when the session's half is present it already carries the target and
            // status, so repeating the device/shell name beside it would duplicate it.
            .when(!live && !has_slot, |row| {
                row.child(
                    div()
                        .truncate()
                        .debug_selector(|| "terminal.shell".to_owned())
                        .child(SharedString::from(self.origin.label().to_owned())),
                )
                .child(components::chip(
                    self.state.label(self.locale),
                    tone,
                    metrics,
                ))
            })
            .when(self.input_busy, |row| {
                row.child(components::chip(
                    match self.locale {
                        Locale::Chinese => "输入缓冲已满，本次输入未发送",
                        Locale::English => "Input buffer full; this input was not sent",
                    },
                    Tone::Warning,
                    metrics,
                ))
            })
            .when_some(self.integration_note(), |row, note| {
                row.child(
                    div()
                        .truncate()
                        .debug_selector(|| "terminal.integration".to_owned())
                        .child(note),
                )
            })
            // Said under a running shell, not only after it stopped: a shell started
            // without the login environment or in a replaced locale still runs, and this
            // is the only place the user learns why a tool is missing or Chinese looks
            // wrong (R14, R15).
            .when_some(self.environment_note(), |row, note| {
                // The whole sentence is in the tooltip: the bar is one line, and a note
                // the user cannot finish reading is not a notice.
                row.child(
                    div()
                        .id("terminal.environment")
                        .truncate()
                        .debug_selector(|| "terminal.environment".to_owned())
                        .tooltip(components::tooltip(note.clone()))
                        .child(note),
                )
            });

        // The session's controls keep their natural width while there is room; in a pane
        // too narrow even for the folded tools this is the group that gives way, so the
        // menu that holds the rest is never the one cut off. It gives way a
        // whole control at a time, from its end: one that does not fit wraps onto a
        // second line, which the group's one-line height hides, instead of being cut
        // through. The session's menu is outside that group and never gives way: it
        // offers every control the bar has no room for (R3, R9).
        // A group narrower than its first control would cut it through; it is then
        // laid out as before, so the measure stays put, but not drawn, and the menu
        // offers all of it.
        let clipped = self.bar_room.get().clipped;
        let natural_width = self.bar_room.get().controls;
        let controls = has_controls.then(|| {
            div()
                .on_children_prepainted(measure_controls)
                .when(clipped, |group| group.invisible())
                // The group is a hair wider than its controls: at a width equal to their
                // sum, rounding alone could wrap the last one off a bar with room for it.
                .when(natural_width > px(0.0), |group| {
                    group.w(natural_width + px(LAYOUT_SLACK * 2.0))
                })
                .flex()
                .flex_wrap()
                .flex_shrink()
                .min_w_0()
                .h(metrics.hit_target())
                .overflow_hidden()
                .items_center()
                .gap(middle_gap)
                .debug_selector(|| "terminal.bar.controls".to_owned())
                .children(slot_controls)
        });
        let middle = div()
            .on_children_prepainted(measure_middle)
            .flex()
            .flex_shrink()
            // The group shrinks down to its menu and no further.
            .min_w(self.bar_room.get().pinned)
            .h(metrics.hit_target())
            .overflow_hidden()
            .items_center()
            .gap(middle_gap)
            .debug_selector(|| "terminal.bar.middle".to_owned())
            .children(controls)
            .children({
                let has_hidden = self.bar_room.get().hidden > 0;
                slot_pinned
                    .into_iter()
                    .enumerate()
                    .map(move |(index, pinned)| {
                        div()
                            .relative()
                            .flex()
                            .flex_none()
                            .items_center()
                            .child(pinned)
                            .when(index == 0 && has_hidden, |slot| {
                                slot.child(
                                    div()
                                        .absolute()
                                        .top(metrics.scale(spacing::HALF))
                                        .right(metrics.scale(spacing::HALF))
                                        .size(metrics.scale(spacing::HAIRLINE))
                                        .rounded_full()
                                        .bg(theme::swatch(shell_palette::ACCENT))
                                        .debug_selector(|| "session.more.overflow".to_owned()),
                                )
                            })
                    })
            });

        session_bar_style(div(), metrics)
            .on_children_prepainted(measure_bar)
            .id("terminal.bar")
            .debug_selector(|| "terminal.bar".to_owned())
            .relative()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .flex_none()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .text_size(metrics.caption_size())
            .text_color(muted)
            .child(left)
            .child(middle)
            .child(self.bar_tools(has_slot, metrics, cx))
            .child(div().absolute().inset_0())
    }

    /// The bar's right group: search and the "more" menu that holds every other tool of
    /// this pane (ADR-7).
    ///
    /// A pane that carries the session's half has one menu, the session's, in the middle
    /// group, so this group is empty. The group is drawn either way, so the bar always
    /// has the same children for its measure.
    fn bar_tools(&self, has_slot: bool, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let target = metrics.hit_target();
        let ux = crate::app::copy::ux_for(self.locale);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .children(self.log_badge(metrics))
            .debug_selector(|| "terminal.bar.tools".to_owned())
            .when(!has_slot, |row| {
                row.child(self.search_button(metrics, strings, cx)).child(
                    components::icon_only_button(Icon::More, metrics)
                        .w(target)
                        .h(target)
                        .when(self.more_menu.is_some(), |button| {
                            button.bg(theme::swatch(shell_palette::SURFACE_SELECTED))
                        })
                        .id("terminal.more")
                        .debug_selector(|| "terminal.more".to_owned())
                        .tooltip(components::tooltip(ux.terminal_more))
                        // Opened on the press, like the session menu, so the grid keeps
                        // the keyboard and Escape still closes it.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                                cx.stop_propagation();
                                this.menu = None;
                                this.menu_link = None;
                                this.menu_cursor = None;
                                this.more_menu = if this.more_menu.is_some() {
                                    None
                                } else {
                                    Some(event.position)
                                };
                                cx.notify();
                            }),
                        ),
                )
            })
    }

    /// Whether the bar's "more" menu is open, for a test.
    #[cfg(test)]
    pub fn more_menu_open_for_test(&self) -> bool {
        self.more_menu.is_some()
    }

    /// Ends the pane's session the way a lost connection does, for the tests of what
    /// a terminal that is over still answers.
    #[cfg(test)]
    pub fn end_for_test(&mut self, cx: &mut Context<Self>) {
        self.line_sender = None;
        self.state = PaneState::Lost(SessionFailure::ConnectionFailed {
            reason: "the connection was lost".to_owned(),
        });
        cx.notify();
    }

    /// The ink one cell's text is drawn in, outside a search, through the same
    /// dimming decision and ink the row painting uses, for the R4 test.
    #[cfg(test)]
    #[must_use]
    pub fn cell_ink_for_test(&self, row: usize, column: usize) -> Option<gpui::Rgba> {
        let snapshot = self.core.snapshot();
        let cell = snapshot.rows.get(row)?.cells.get(column)?;
        let canvas = color_of(palette::BACKGROUND);
        let background = cell_background(cell, canvas).unwrap_or(canvas);
        let dimmed = cell_dimmed(
            cell.attributes.dim,
            !self.state.accepts_input(),
            cell.selected,
            None,
        );
        Some(ink(color_of(cell.foreground), background, dimmed))
    }

    /// Whether the open details' "More" menu is open, for a test.
    #[cfg(test)]
    #[must_use]
    pub fn block_more_open_for_test(&self) -> bool {
        self.block_more_open
    }

    /// The words of the menu's reset row, for a test.
    #[cfg(test)]
    pub fn font_reset_label_for_test(&self) -> String {
        self.font_reset_label()
    }

    /// Which rows of the "more" menu can be activated, for a test.
    #[cfg(test)]
    pub fn more_menu_selectable_for_test(&self) -> Vec<bool> {
        self.more_menu_rows()
            .iter()
            .map(|row| match row {
                MenuRow::Context(_, enabled) | MenuRow::Tool(_, enabled) => *enabled,
                MenuRow::Submenu => true,
                MenuRow::Divider => false,
            })
            .collect()
    }

    /// Takes a size from the settings, for a test of what "reset" goes back to.
    #[cfg(test)]
    pub fn set_base_font_size_for_test(&mut self, size: f32, cx: &mut Context<Self>) {
        self.set_base_font_size(size, cx);
    }

    /// Every label of the right-click menu as it would open now, its submenu's rows
    /// included, for a test that looks for a row two menus share.
    #[cfg(test)]
    pub fn context_menu_labels_for_test(&self, cx: &mut Context<Self>) -> Vec<&'static str> {
        let mut labels = Vec::new();
        for row in self.context_menu_rows(cx) {
            match row {
                MenuRow::Context(command, _) => labels.push(self.context_command_visual(command).0),
                MenuRow::Submenu => {
                    labels.push(
                        crate::app::copy::menus_redesign_ux::menus_redesign_ux_for(self.locale)
                            .split_submenu,
                    );
                    labels.extend(
                        Self::SPLIT_COMMANDS.map(|command| self.context_command_visual(command).0),
                    );
                }
                MenuRow::Divider | MenuRow::Tool(..) => {}
            }
        }
        labels
    }

    /// Opens the bar's "more" menu the way the keyboard shortcut does, for a test
    /// of the layers Escape walks.
    #[cfg(test)]
    pub fn open_tools_menu_for_test(&mut self, cx: &mut Context<Self>) {
        self.open_tools_menu(cx);
    }

    /// Whether the font can still step down and up: a step past either bound would
    /// do nothing, so the menu says so instead of offering it.
    fn font_steps(&self) -> (bool, bool) {
        (
            self.font_size > shellune_terminal::MIN_FONT_SIZE + f32::EPSILON,
            self.font_size < shellune_terminal::MAX_FONT_SIZE - f32::EPSILON,
        )
    }

    /// "Reset font size (14px)", in the pane's language.
    fn font_reset_label(&self) -> String {
        crate::app::copy::fill(
            crate::app::copy::ux_for(self.locale).terminal_font_reset,
            &[("size", &format!("{:.0}", self.base_font_size))],
        )
    }

    /// The entries of this pane's own "more" menu (R3, ADR-7): copy, the command blocks
    /// switch, a hairline and the font row, in the order of [`Self::more_menu_rows`].
    fn tool_entries(&self, metrics: Metrics, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let strings = self.locale.strings();
        let can_copy = self.core.has_selection();
        let selected = |index: usize| self.menu_cursor == Some(index);
        // A shortcut reads the same here as in the context menu and the session's
        // "more" menu (R5).
        let copy = components::menu_entry_selected(
            strings.terminal_copy,
            "terminal.more.copy",
            Some(Icon::Copy),
            can_copy,
            false,
            selected(0),
            metrics,
        )
        .when_some(self.shortcuts.copy.clone(), |entry, shortcut| {
            entry.child(components::menu_shortcut(
                SharedString::from(shortcut),
                metrics,
            ))
        });
        let copy = if can_copy {
            copy.on_click(cx.listener(|this, _event, window, cx| {
                this.run_tool_command(ToolCommand::Copy, window, cx);
            }))
        } else {
            copy
        };
        let mode = components::menu_entry_selected(
            strings.terminal_mode_blocks,
            "terminal.more.mode",
            Some(Icon::Layers),
            true,
            false,
            selected(1),
            metrics,
        )
        .when(self.command_blocks_on(), |entry| {
            entry.child(components::menu_check(metrics))
        })
        .on_click(cx.listener(|this, _event, window, cx| {
            this.run_tool_command(ToolCommand::Mode, window, cx);
        }));
        let step = match self.menu_cursor {
            Some(3) => Some(FontStep::Decrease),
            Some(4) => Some(FontStep::Reset),
            Some(5) => Some(FontStep::Increase),
            _ => None,
        };
        vec![
            copy.into_any_element(),
            mode.into_any_element(),
            components::menu_divider(metrics).into_any_element(),
            self.font_row(metrics, step, cx),
        ]
    }

    /// The font row of this terminal for a menu - smaller, the size, larger - in the
    /// pane's own "more" menu and in the session's (R3, ADR-1). The steps leave the menu
    /// open so a size can be stepped more than once, and a press on the size puts the
    /// default back; the grid size is stated in the size's tooltip. `highlight` is the
    /// step the keyboard is on.
    pub(crate) fn font_row(
        &self,
        metrics: Metrics,
        highlight: Option<FontStep>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let redesign = crate::app::copy::menus_redesign_ux::menus_redesign_ux_for(self.locale);
        let font_changed = (self.font_size - self.base_font_size).abs() >= f32::EPSILON;
        let (can_shrink, can_grow) = self.font_steps();
        // The font row: its name, then [A- | 14px | A+]. The size in the middle resets
        // it, and its tooltip states what the reset goes back to and the grid size.
        let hover = theme::swatch(shell_palette::SURFACE_HOVER);
        let marked = theme::swatch_over(shell_palette::SURFACE_SELECTED, shell_palette::RAISED);
        let step = |selector: &'static str,
                    face: gpui::AnyElement,
                    enabled: bool,
                    is_marked: bool,
                    tip: String,
                    wide: bool| {
            div()
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(metrics.compact_control_height())
                .when(wide, |cell| cell.px(metrics.scale(spacing::TIGHT)))
                .when(!wide, |cell| cell.w(metrics.compact_control_height()))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .font_family(monospace_family())
                .text_color(theme::swatch(if enabled {
                    shell_palette::TEXT_PRIMARY
                } else {
                    shell_palette::DISABLED_TEXT
                }))
                .when(is_marked, |cell| cell.bg(marked))
                .when(enabled && !is_marked, |cell| {
                    cell.cursor_pointer().hover(move |style| style.bg(hover))
                })
                .tooltip(components::tooltip(SharedString::from(tip)))
                .child(face)
        };
        let with_key = |label: &str, key: &Option<String>| match key {
            Some(key) if !key.is_empty() => format!("{label} ({key})"),
            _ => label.to_owned(),
        };
        let decrease = step(
            "terminal.more.font.decrease",
            div().child("A\u{2212}").into_any_element(),
            can_shrink,
            highlight == Some(FontStep::Decrease),
            with_key(redesign.font_smaller_tip, &self.shortcuts.font_decrease),
            false,
        );
        let value_tip = crate::app::copy::fill(
            redesign.font_value_tip,
            &[
                ("reset", &self.font_reset_label()),
                ("grid", &self.grid_label()),
            ],
        );
        let reset = step(
            "terminal.more.font.reset",
            div()
                .child(SharedString::from(format!("{:.0}px", self.font_size)))
                .into_any_element(),
            true,
            highlight == Some(FontStep::Reset),
            with_key(&value_tip, &self.shortcuts.font_reset),
            true,
        );
        let increase = step(
            "terminal.more.font.increase",
            div().child("A+").into_any_element(),
            can_grow,
            highlight == Some(FontStep::Increase),
            with_key(redesign.font_larger_tip, &self.shortcuts.font_increase),
            false,
        );
        let decrease = if can_shrink {
            decrease.on_click(cx.listener(|this, _event, _window, cx| {
                this.run_font_step(FontStep::Decrease, cx);
            }))
        } else {
            decrease
        };
        // The size is always pressable: back at the default it changes nothing.
        let reset = reset.on_click(cx.listener(move |this, _event, _window, cx| {
            if font_changed {
                this.run_font_step(FontStep::Reset, cx);
            }
        }));
        let increase = if can_grow {
            increase.on_click(cx.listener(|this, _event, _window, cx| {
                this.run_font_step(FontStep::Increase, cx);
            }))
        } else {
            increase
        };
        div()
            .debug_selector(|| "terminal.more.font".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .h(metrics.compact_control_height())
            .pl(metrics.scale(spacing::TIGHT))
            .text_size(metrics.label_size())
            .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
            .child(div().flex_none().size(metrics.small_icon_size()).child(
                crate::app::icons::icon(
                    Icon::TextSize,
                    metrics.small_icon_size(),
                    theme::swatch(shell_palette::TEXT_MUTED),
                ),
            ))
            .child(
                div()
                    .debug_selector(|| "terminal.more.font.label".to_owned())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(redesign.font_row),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(decrease)
                    .child(reset)
                    .child(increase),
            )
            .into_any_element()
    }

    /// The bar's own "more" menu: every tool of the pane but search (ADR-7).
    ///
    /// Only a pane that does not carry the session's half has it: the other's tools are
    /// in the session's menu, for the button and the shortcut alike (ADR-1).
    fn more_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let position = self.more_menu?;
        let metrics = theme::metrics();
        let viewport = window.viewport_size();
        let menu = components::menu_card("terminal.more.menu", metrics)
            .id("terminal.more.menu.scroll")
            .track_scroll(&self.more_scroll)
            .max_w(viewport.width - metrics.scale(spacing::TIGHT) * 2.0)
            .max_h(
                (viewport.height - metrics.scale(spacing::LOOSE))
                    .max(metrics.scale(components::MENU_MIN_WIDTH)),
            )
            .overflow_y_scroll()
            .children(self.tool_entries(metrics, cx));
        Some(
            gpui::deferred(
                gpui::anchored().position(gpui::Point::default()).child(
                    div()
                        .relative()
                        .w(viewport.width)
                        .h(viewport.height)
                        .child(
                            div()
                                .id("terminal.more.backdrop")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                                    this.more_menu = None;
                                    this.menu_cursor = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            // Above the button that opened it, its right edge at the
                            // press: the bar is the bottom edge of the pane.
                            gpui::anchored()
                                .position(position)
                                .anchor(gpui::Corner::BottomRight)
                                .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                                .child(theme::enter(
                                    div()
                                        .occlude()
                                        .pb(metrics.scale(spacing::HAIRLINE))
                                        .child(menu),
                                    "terminal.more.enter",
                                    theme::Enter::Rise,
                                )),
                        ),
                ),
            )
            .with_priority(3),
        )
    }

    /// Lights the cursor and keeps it lit for one blink: it was just typed at or
    /// written past. A resting cursor starts to blink again.
    fn wake_cursor(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let was_dark = std::mem::take(&mut self.cursor_blink.dark);
        self.cursor_blink.lit_until = Some(now + CURSOR_BLINK);
        self.cursor_blink.used_at = Some(now);
        if was_dark || !self.cursor_blink.running {
            // A dark cursor is drawn lit again: what woke it may not redraw by itself. The
            // next frame also starts the timer, if the pane has the keyboard.
            cx.notify();
        }
    }

    fn cursor_should_blink(&self) -> bool {
        self.style_config.cursor_blink
            && self.core.cursor_style().blinking
            && theme::motion_allowed()
    }

    /// Follows the keyboard into and out of this pane.
    ///
    /// A pane in a tab that is not shown is not drawn, so its own frames cannot tell
    /// that the keyboard left. GPUI also reports the window going behind another one
    /// and coming back this way.
    fn watch_cursor_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = window.window_handle().window_id();
        if matches!(&self.cursor_blink.watch, Some((watched, _)) if *watched == id) {
            return;
        }
        let focus = self.focus.clone();
        let came = cx.on_focus(&focus, window, |pane, _window, cx| pane.wake_cursor(cx));
        let left = cx.on_blur(&focus, window, |pane, _window, _cx| {
            pane.cursor_blink.live = false;
            pane.cursor_blink.dark = false;
        });
        self.cursor_blink.watch = Some((id, [came, left]));
    }

    /// Starts the blink while the pane holds the keyboard of the window in front. The
    /// timer stops on its own once that ends, blinking is turned off, or nothing has
    /// happened for [`CURSOR_REST`]; the cursor is then lit and nothing wakes for it.
    fn drive_cursor_blink(&mut self, focused: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_cursor_focus(window, cx);
        let now = cx.background_executor().now();
        let live = focused && window.is_window_active();
        if live && !self.cursor_blink.live {
            self.cursor_blink.used_at = Some(now);
        }
        self.cursor_blink.live = live;
        if !live || !self.cursor_should_blink() {
            self.cursor_blink.dark = false;
            return;
        }
        if self.cursor_blink.running || self.cursor_blink.resting(now) {
            return;
        }
        self.cursor_blink.running = true;
        cx.spawn(async move |pane, cx| {
            loop {
                cx.background_executor().timer(CURSOR_BLINK).await;
                let keep = pane
                    .update(cx, |pane, cx| {
                        let now = cx.background_executor().now();
                        if !pane.cursor_blink.live
                            || !pane.cursor_should_blink()
                            || pane.cursor_blink.resting(now)
                        {
                            pane.cursor_blink.running = false;
                            if std::mem::take(&mut pane.cursor_blink.dark) {
                                cx.notify();
                            }
                            return false;
                        }
                        let held = pane.cursor_blink.lit_until.is_some_and(|until| now < until);
                        let dark = !held && !pane.cursor_blink.dark;
                        if pane.cursor_blink.dark != dark {
                            pane.cursor_blink.dark = dark;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether the blink's timer is running, and whether the cursor is dark now.
    #[cfg(test)]
    pub fn cursor_blink_for_test(&self) -> (bool, bool) {
        (self.cursor_blink.running, self.cursor_blink.dark)
    }

    /// One row of the grid, drawn in three layers, every piece at its own column:
    /// the backgrounds, the cursor, then the text and the drawn shapes on top.
    ///
    /// Positions come from the column, never from the width of the glyphs drawn
    /// before: a character from a fallback face (a frame line, an icon, a CJK
    /// character) is drawn in its cell and cannot push the rest of the row off its
    /// columns.
    fn row(
        &self,
        index: usize,
        snapshot: &Snapshot,
        focused: bool,
        images_under_text: &[PlacedRenderImage],
    ) -> gpui::Div {
        let cell = self.cell.sanitized();
        let (width, height) = (cell.width, cell.height);
        let mut element = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(height))
            .whitespace_nowrap()
            .debug_selector(move || format!("terminal.row.{index}"));
        let Some(row) = snapshot.rows.get(index) else {
            return element;
        };
        let canvas_color = color_of(palette::BACKGROUND);
        let cursor_color = color_of(palette::CURSOR);
        // In the dark half of its blink the focused cursor is not drawn, and the
        // character under a block cursor takes its own colours again.
        let blink_dark = focused && self.cursor_blink.dark;
        let cursor = snapshot.cursor.filter(|cursor| {
            cursor.row == index && cursor.shape != CursorShape::Hidden && !blink_dark
        });
        // A focused block cursor is solid, and the character under it is drawn in
        // the canvas colour so it stays legible.
        let solid_cursor = cursor
            .filter(|cursor| focused && cursor.shape == CursorShape::Block)
            .map(|cursor| cursor.column);
        let x = |column: usize| px(column as f32 * width);
        let search_marks = self.row_search_matches(index, &row.cells);
        // Where a ligature has to break (R9). The cursor's column is taken whether or
        // not the blink has it drawn, so a ligature does not form and break in time
        // with the blink.
        let ligatures = self.resolved_font.ligatures;
        let cursor_column = snapshot
            .cursor
            .filter(|cursor| cursor.row == index && cursor.shape != CursorShape::Hidden)
            .map(|cursor| cursor.column);

        // Backgrounds: one rectangle per stretch of cells with the same colour.
        let mut column = 0;
        let mut stretch: Option<(usize, usize, gpui::Rgba, Option<bool>)> = None;
        let mut backgrounds = Vec::new();
        for (cell_index, rendered) in row.cells.iter().enumerate() {
            let span = rendered.width.max(1);
            let search_hit = if rendered.selected {
                None
            } else {
                search_marks.get(cell_index).copied().flatten()
            };
            let background = match search_hit {
                Some(true) => Some(theme::swatch(shell_palette::ACCENT)),
                Some(false) => Some(Tone::Warning.chip_background()),
                None => cell_background(rendered, canvas_color),
            };
            match (&mut stretch, background) {
                (Some((_, end, color, prev_hit)), Some(next))
                    if *color == next && *prev_hit == search_hit && *end == column =>
                {
                    *end = column + span;
                }
                (_, next) => {
                    backgrounds.extend(stretch.take());
                    stretch = next.map(|color| (column, column + span, color, search_hit));
                }
            }
            column += span;
        }
        backgrounds.extend(stretch);
        if !backgrounds.is_empty() && search_marks.is_empty() {
            // Colour bands have no layout or input of their own. Paint them in
            // a single row element, behind the cursor and the text runs.
            //
            // Their edges are snapped to whole device pixels: a line height such as
            // 17.5 at 150% puts a row's edge inside a pixel, and two rows that each
            // half-cover it leave a dark crack between bands of one colour (a status
            // line, a selection, a full-screen program's background).
            element = element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let scale = window.scale_factor();
                        let snap = |value: Pixels| device_pixel(value, scale);
                        let top = snap(bounds.origin.y);
                        let bottom = snap(bounds.origin.y + bounds.size.height);
                        for (start, end, color, _) in backgrounds {
                            let left = snap(bounds.origin.x + px(start as f32 * width));
                            let right = snap(bounds.origin.x + px(end as f32 * width));
                            let band = Bounds::new(
                                point(left, top),
                                gpui::size(right - left, bottom - top),
                            );
                            window.paint_quad(gpui::fill(band, color));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        } else {
            for (start, end, color, search_hit) in backgrounds {
                let bg = div()
                    .absolute()
                    .top_0()
                    .left(x(start))
                    .w(x(end - start))
                    .h(px(height))
                    .bg(color)
                    .when(search_hit == Some(false), |box_div| {
                        box_div
                            .border_b_1()
                            .border_color(Tone::Warning.text())
                            .debug_selector(|| "terminal.search.match".to_owned())
                    })
                    .when(search_hit == Some(true), |box_div| {
                        box_div.debug_selector(|| "terminal.search.match.current".to_owned())
                    });
                element = element.child(bg);
            }
        }
        // Images between the backgrounds and the text: the part of each that falls
        // in this row (R10).
        if let Some(images) = row_image_layer(index, height, images_under_text) {
            element = element.child(images);
        }

        if let Some(cursor) = cursor {
            let left = x(cursor.column);
            let caret = px(CARET_WIDTH);
            let mark = div()
                .absolute()
                .left(left)
                .debug_selector(|| "terminal.cursor".to_owned());
            element = element.child(match cursor.shape {
                CursorShape::Beam => mark.top_0().w(caret).h(px(height)).bg(cursor_color),
                CursorShape::Underline => mark
                    .top(px(height - CARET_WIDTH))
                    .w(px(width))
                    .h(caret)
                    .bg(cursor_color),
                CursorShape::Block if focused => {
                    mark.top_0().w(px(width)).h(px(height)).bg(cursor_color)
                }
                // Unfocused, or asked for: an outline, so the text stays readable
                // and the pane shows it does not have the keyboard.
                _ => mark
                    .top_0()
                    .w(px(width))
                    .h(px(height))
                    .border_1()
                    .border_color(cursor_color),
            });
        }

        // Text and shapes.
        let stroke = (self.font_size / 13.0).round().max(1.0);
        let mut column = 0;
        let mut run: Option<TextRun> = None;
        let mut shapes: Option<ShapeRun> = None;
        let mut pieces: Vec<gpui::Div> = Vec::new();
        // Backgrounds, selection and the cursor have already been placed. Plain
        // spaces after the final glyph need neither contrast calculations nor shaping.
        let glyph_cells = row
            .cells
            .iter()
            .rposition(|cell| {
                cell.text != " " || cell.attributes.underline || cell.attributes.strikethrough
            })
            .map_or(0, |last| last + 1);
        let mut last_ink = None;
        // A session that is over keeps its last screen in a quieter ink, so it reads
        // as history rather than a live prompt; selection and search highlights keep
        // theirs, since those are what a reader is acting on now (R4).
        let ended = !self.state.accepts_input();
        for (cell_index, rendered) in row.cells[..glyph_cells].iter().enumerate() {
            let span = rendered.width.max(1);
            let search_hit = if rendered.selected {
                None
            } else {
                search_marks.get(cell_index).copied().flatten()
            };
            let background = match search_hit {
                Some(true) => theme::swatch(shell_palette::ACCENT),
                Some(false) => Tone::Warning.chip_background(),
                None => cell_background(rendered, canvas_color).unwrap_or(canvas_color),
            };
            let ink = if solid_cursor == Some(column) {
                canvas_color
            } else if search_hit == Some(true) {
                theme::swatch(shell_palette::ON_ACCENT)
            } else {
                let key = (
                    rendered.foreground,
                    background,
                    cell_dimmed(
                        rendered.attributes.dim,
                        ended,
                        rendered.selected,
                        search_hit,
                    ),
                );
                match last_ink {
                    Some((previous, ink)) if previous == key => ink,
                    _ => {
                        let value = ink(color_of(key.0), background, key.2);
                        last_ink = Some((key, value));
                        value
                    }
                }
            };
            let hovered_link_cell = self.hovered_link.as_ref().is_some_and(|link| {
                link.spans
                    .iter()
                    .any(|(row, columns)| *row == index && columns.contains(&column))
            });
            let style = TextStyle {
                ink,
                bold: rendered.attributes.bold,
                italic: rendered.attributes.italic,
                underline: rendered.attributes.underline || hovered_link_cell,
                strike: rendered.attributes.strikethrough,
            };
            let mut characters = rendered.text.chars();
            let first = characters.next().unwrap_or(' ');
            let single = characters.next().is_none();
            let drawn = if single { glyphs::shape(first) } else { None };

            if let Some(shape) = drawn {
                flush_text(&mut run, &mut pieces, cell, self.font_size, index);
                let joins = shapes.as_ref().is_some_and(|current| {
                    current.character == first
                        && current.ink == ink
                        && current.end == column
                        && shape.tiles_horizontally()
                });
                if joins {
                    if let Some(current) = shapes.as_mut() {
                        current.end = column + span;
                    }
                } else {
                    flush_shapes(&mut shapes, &mut pieces, cell, stroke, index);
                    shapes = Some(ShapeRun {
                        character: first,
                        shape,
                        ink,
                        start: column,
                        end: column + span,
                    });
                }
            } else {
                flush_shapes(&mut shapes, &mut pieces, cell, stroke, index);
                let blank = rendered.text.trim().is_empty();
                let ascii = single && first.is_ascii() && span == 1;
                let bond = RunBond {
                    background,
                    cursor: cursor_column == Some(column),
                };
                let continues = run.as_mut().filter(|current| {
                    current.style == style
                        && current.end == column
                        && current.glyphs.is_ascii() == ascii
                        && (!ligatures || current.bond == bond)
                });
                if let Some(current) = continues {
                    current.glyphs.push(&rendered.text, span);
                    current.end = column + span;
                } else {
                    flush_text(&mut run, &mut pieces, cell, self.font_size, index);
                    if !blank || style.underline || style.strike {
                        let mut glyphs = if ascii {
                            RunGlyphs::Ascii(String::new())
                        } else {
                            RunGlyphs::Centered(Vec::with_capacity(1))
                        };
                        glyphs.push(&rendered.text, span);
                        run = Some(TextRun {
                            glyphs,
                            style,
                            bond,
                            start: column,
                            end: column + span,
                        });
                    }
                }
            }
            column += span;
        }
        flush_text(&mut run, &mut pieces, cell, self.font_size, index);
        flush_shapes(&mut shapes, &mut pieces, cell, stroke, index);
        element.children(pieces)
    }

    /// Maps active search hits on `row_index` to per-cell highlight states (`Some(true)`
    /// for the current match, `Some(false)` for other matches on screen).
    fn row_search_matches(&self, row_index: usize, cells: &[RenderedCell]) -> Vec<Option<bool>> {
        if !self.search_open || self.search_hits.is_empty() || self.alternate_screen() {
            return Vec::new();
        }
        let grid_line = i32::try_from(row_index).unwrap_or(0)
            - i32::try_from(self.core.display_offset()).unwrap_or(0);
        let first = self.search_hits.partition_point(|hit| hit.line < grid_line);
        let remaining = &self.search_hits[first..];
        let row_hits = &remaining[..remaining.partition_point(|hit| hit.line == grid_line)];
        if row_hits.is_empty() {
            return Vec::new();
        }
        let current = self
            .search_hits
            .get(self.search_at)
            .filter(|hit| hit.line == grid_line);
        // Hits are byte offsets in the line's search text, and the blanks a tab
        // skips over are cells without bytes in it, so counting drawn cell text
        // would place every hit after a tab wrong. The core's per-column byte
        // ranges are the same walk the search text is, so a cell is painted when
        // a hit overlaps the bytes of the grid columns it spans.
        let offsets = self.core.line_cell_offsets(grid_line);
        if offsets.is_empty() {
            return Vec::new();
        }
        let overlap = |hit: &HistoryPosition, start: usize, end: usize| {
            hit.column < end && hit.column + hit.length > start
        };
        let mut marks = Vec::with_capacity(cells.len());
        let mut column = 0;
        for cell in cells {
            let span = cell.width.max(1);
            let first = column.min(offsets.len() - 1);
            let last = (column + span).min(offsets.len()) - 1;
            column += span;
            let (start, end) = (offsets[first].start, offsets[last].end);
            // A tab-fill blank or a spacer has no bytes: start == end and no hit
            // can overlap it, so it is never painted for bytes it does not hold.
            // More than one match can fall in a single displayed grapheme.
            let matched = row_hits.iter().any(|hit| overlap(hit, start, end));
            marks.push(matched.then(|| current.is_some_and(|hit| overlap(hit, start, end))));
        }
        marks
    }

    fn history_completion(&self) -> Option<&str> {
        if !self.inline_history_suggestions_enabled
            || !self.state.accepts_input()
            || matches!(self.origin, PaneOrigin::Serial { .. })
            || self.marked.is_some()
            || self.search_open
            || self.pending_paste.is_some()
            || self.menu.is_some()
            || self.more_menu.is_some()
        {
            return None;
        }
        self.core.history_completion()
    }

    fn composition_overlay(&self, snapshot: &Snapshot) -> Option<gpui::Div> {
        if self.search_captures_keyboard() {
            return None;
        }
        let marked = self.marked.as_ref()?;
        let cell = self.cell.sanitized();
        let cursor = snapshot.cursor?;
        Some(
            div()
                .absolute()
                .left(px(cursor.column as f32 * cell.width))
                .top(px(cursor.row as f32 * cell.height))
                .px(px(spacing::HALF))
                // Opaque, so the cells under the composition do not show through it.
                .bg(theme::swatch_over(
                    shell_palette::SURFACE_SELECTED,
                    shell_palette::SURFACE,
                ))
                .border_1()
                .border_color(theme::swatch(shell_palette::ACCENT))
                .text_size(px(self.font_size))
                .line_height(px(cell.height))
                .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                .debug_selector(|| "terminal.composition".to_owned())
                .child(SharedString::from(marked.clone())),
        )
    }

    fn search_button(
        &self,
        metrics: Metrics,
        strings: &crate::app::copy::Strings,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // The same check as every other entry: a full-screen program's screen has no
        // history to search, so the button is drawn unavailable with the reason in its
        // tooltip, and a click does nothing (R1).
        if !self.can_search() {
            return div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(metrics.hit_target())
                .h(metrics.hit_target())
                .rounded(px(radius::MEDIUM))
                .child(crate::app::icons::icon(
                    Icon::Search,
                    metrics.small_icon_size(),
                    theme::swatch(shell_palette::DISABLED_TEXT),
                ))
                .id("terminal.search")
                .debug_selector(|| "terminal.search".to_owned())
                .child(div().debug_selector(|| "terminal.search.unavailable".to_owned()))
                .tooltip(components::tooltip(SharedString::from(
                    self.search_button_tip(strings),
                )));
        }
        components::icon_only_button(Icon::Search, metrics)
            .w(metrics.hit_target())
            .h(metrics.hit_target())
            .id("terminal.search")
            .debug_selector(|| "terminal.search".to_owned())
            .tooltip(components::tooltip(SharedString::from(
                self.search_button_tip(strings),
            )))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.toggle_search(window, cx);
            }))
    }

    /// The search button's tooltip: the action and its key, or why it cannot run.
    fn search_button_tip(&self, strings: &crate::app::copy::Strings) -> String {
        if self.can_search() {
            Self::with_shortcut(strings.terminal_search, &self.shortcuts.search)
        } else {
            strings.terminal_search_unavailable.to_owned()
        }
    }

    /// What the shell could not be given at startup, in the pane's language (R14, R15).
    ///
    /// The session reports these once. They are drawn in the bar under the grid,
    /// because a shell running in the environment the window manager passed down, or
    /// in a locale that cannot encode Chinese, is a silent degradation the user has to
    /// be able to see rather than guess at. The wording carries no value of any
    /// variable, so nothing about the environment is disclosed by showing it.
    fn environment_note(&self) -> Option<SharedString> {
        if self.environment_notes.is_empty() {
            return None;
        }
        let strings = self.locale.strings();
        let messages: Vec<&'static str> = self
            .environment_notes
            .iter()
            .map(|note| match note {
                ShellEnvironmentNote::LoginEnvironmentUnavailable => {
                    strings.terminal_environment_unavailable
                }
                ShellEnvironmentNote::LoginEnvironmentUnreadable => {
                    strings.terminal_environment_unreadable
                }
                ShellEnvironmentNote::LocaleReplaced => {
                    strings.terminal_environment_locale_replaced
                }
                ShellEnvironmentNote::LocaleAdded => strings.terminal_environment_locale_added,
            })
            .collect();
        Some(SharedString::from(messages.join(" \u{00B7} ")))
    }

    /// The degradation note the bar is drawing, so a test reads what the user reads.
    #[cfg(test)]
    #[must_use]
    pub fn environment_note_for_test(&self) -> Option<String> {
        self.environment_note().map(|note| note.to_string())
    }

    /// Puts the notes a degraded start would report on this pane (R14, R15).
    #[cfg(test)]
    pub fn set_environment_notes_for_test(
        &mut self,
        notes: Vec<ShellEnvironmentNote>,
        cx: &mut Context<Self>,
    ) {
        self.environment_notes = notes;
        cx.notify();
    }

    fn integration_note(&self) -> Option<&'static str> {
        if self.alternate_screen() || self.core.presentation() != TerminalMode::Integrated {
            return None;
        }
        let strings = self.locale.strings();
        if self.core.integration_failed() {
            Some(strings.terminal_blocks_failed)
        } else if !self.core.shows_command_blocks() {
            // A shell that never reported a block says why when the reason is known:
            // the switch is off or the shell is not covered, which is not a failure
            // (R1).
            let linkage = crate::app::copy::terminal_linkage_ux::terminal_linkage_for(self.locale);
            Some(match self.integration {
                IntegrationStatus::LocalOff => linkage.blocks_integration_off,
                IntegrationStatus::Unsupported => linkage.blocks_integration_unsupported,
                IntegrationStatus::InstallFailed => linkage.blocks_integration_install_failed,
                IntegrationStatus::RemoteOff => linkage.blocks_remote_integration_off,
                IntegrationStatus::RemoteSkipped => linkage.blocks_remote_integration_skipped,
                IntegrationStatus::Unknown | IntegrationStatus::Loaded => {
                    strings.terminal_no_blocks
                }
            })
        } else {
            None
        }
    }

    /// Records whether the shell was started with the integration (R1).
    pub fn set_integration_status(&mut self, status: IntegrationStatus, cx: &mut Context<Self>) {
        if self.integration != status {
            self.integration = status;
            cx.notify();
        }
    }

    /// Whether the shell was started with the integration, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn integration_status_for_test(&self) -> IntegrationStatus {
        self.integration
    }

    /// The block panel's note while it shows no blocks, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn integration_note_for_test(&self) -> Option<&'static str> {
        self.integration_note()
    }

    /// Asks for the SSH integration line to be typed at the first prompt (R1,
    /// ADR-2): once the output has been quiet for [`REMOTE_BOOTSTRAP_QUIET`] with the
    /// cursor after a prompt on the primary screen and no login script at work.
    pub fn arm_remote_bootstrap(&mut self, cx: &mut Context<Self>) {
        if self.remote_bootstrap != RemoteBootstrap::Off {
            return;
        }
        self.remote_bootstrap = RemoteBootstrap::Armed;
        self.schedule_remote_bootstrap(cx);
    }

    /// (Re)starts the quiet-period timer of an armed bootstrap.
    fn schedule_remote_bootstrap(&mut self, cx: &mut Context<Self>) {
        if self.remote_bootstrap != RemoteBootstrap::Armed {
            return;
        }
        let timer = cx.background_executor().timer(REMOTE_BOOTSTRAP_QUIET);
        self.remote_bootstrap_timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.remote_bootstrap_timer = None;
                pane.try_remote_bootstrap(cx);
            });
        }));
    }

    /// Gives up on a waiting SSH integration line for good, and says so in the
    /// block panel.
    fn skip_remote_bootstrap(&mut self, cx: &mut Context<Self>) {
        if self.remote_bootstrap != RemoteBootstrap::Armed {
            return;
        }
        self.remote_bootstrap = RemoteBootstrap::Done;
        self.remote_bootstrap_timer = None;
        if self.integration == IntegrationStatus::Loaded {
            self.set_integration_status(IntegrationStatus::RemoteSkipped, cx);
        }
    }

    /// Types the bootstrap line when the terminal sits at a shell prompt nobody has
    /// typed at.
    fn try_remote_bootstrap(&mut self, cx: &mut Context<Self>) {
        if self.remote_bootstrap != RemoteBootstrap::Armed {
            return;
        }
        if !self.state.accepts_input() || self.alternate_screen() {
            // A full-screen program (tmux, a menu) owns the input: typing a shell line
            // into it would be wrong, so the session stays without the integration.
            self.skip_remote_bootstrap(cx);
            return;
        }
        let script_busy = self.automation.model.script_armed()
            || self
                .automation
                .model
                .script_status()
                .is_some_and(|status| status.is_active());
        if script_busy {
            return;
        }
        let snapshot = self.core.snapshot();
        let Some(cursor) = snapshot.cursor else {
            return;
        };
        let column = cursor.column;
        let before_cursor = snapshot
            .rows
            .get(cursor.row)
            .map(|row| {
                let mut text = String::new();
                let mut at = 0;
                for cell in &row.cells {
                    if at >= column {
                        break;
                    }
                    text.push_str(&cell.text);
                    at += cell.width.max(1);
                }
                text
            })
            .unwrap_or_default();
        if column == 0 || !looks_like_shell_prompt(&before_cursor) {
            // Not at a shell prompt (yet): a password or menu prompt is left alone,
            // and the next output restarts the wait.
            return;
        }
        let line = shellune_terminal::ssh_bootstrap_command(column, self.grid.cols);
        self.remote_bootstrap = RemoteBootstrap::Done;
        self.remote_bootstrap_timer = None;
        // Ctrl-U first clears anything already on the line, so the bootstrap never
        // runs glued to partial input.
        self.type_text(&format!("\u{15}{line}\r"), cx);
    }

    /// Rebuilds the cached block id list when anything it is keyed by changed (R5):
    /// the blocks themselves (their generation), the query, the filter or the
    /// search switches. An unchanged key reuses the same rows, so output that does
    /// not touch the blocks costs no list work at all.
    fn refresh_listed_ids(&mut self) {
        // An evicted block keeps a tombstone open, but its four live detail actions
        // do not exist anymore. Never leave the keyboard on controls that are not
        // drawn; the rows are the visible owner it falls back to (R2, ADR-6).
        if matches!(self.blocks_part, BlocksPart::Detail(_))
            && self
                .block_details
                .is_some_and(|id| self.core.command_block_meta(id).is_none())
        {
            self.blocks_part = BlocksPart::Rows;
        }
        let generation = self.core.block_generation();
        let keyed = self.listed_ids.as_ref().is_some_and(|cached| {
            cached.generation == generation
                && cached.query == self.search_query
                && cached.filter == self.block_filter
                && cached.options == self.search_options
        });
        if keyed {
            return;
        }
        #[cfg(test)]
        self.listed_ids_searches
            .set(self.listed_ids_searches.get() + 1);
        let result =
            self.core
                .search_block_ids(&self.search_query, self.block_filter, self.search_options);
        let rows = result.map(|ids| {
            std::sync::Arc::new(
                ids.iter()
                    .filter_map(|id| self.core.command_block_meta(*id))
                    .collect::<Vec<BlockRowData>>(),
            )
        });
        self.listed_ids = Some(ListedIds {
            generation,
            query: self.search_query.clone(),
            filter: self.block_filter,
            options: self.search_options,
            rows,
        });
        // A row the cursor names may be gone under the new key; clamp rather than
        // point past the list.
        let count = self.listed_row_count();
        if count == 0 {
            self.block_row = 0;
        } else if self.block_row >= count {
            self.block_row = count - 1;
        }
    }

    /// The command text one visible virtualized row draws. This is intentionally
    /// not part of the cached list: only a row GPUI actually builds pays for its
    /// command, and no row ever asks for the retained output (R5).
    fn command_for_visible_block_row(&self, id: CommandBlockId) -> String {
        #[cfg(test)]
        self.visible_row_commands
            .set(self.visible_row_commands.get() + 1);
        self.core.command_block_command(id).unwrap_or_default()
    }

    /// Rows in the cached list, or none before the first refresh or when the query
    /// cannot be read.
    fn listed_row_count(&self) -> usize {
        self.listed_ids
            .as_ref()
            .and_then(|cached| cached.rows.as_ref().ok())
            .map_or(0, |rows| rows.len())
    }

    /// The selected row's block, when the rows are listed.
    fn selected_block_id(&self) -> Option<CommandBlockId> {
        self.listed_ids
            .as_ref()
            .and_then(|cached| cached.rows.as_ref().ok())
            .and_then(|rows| rows.get(self.block_row))
            .map(|row| row.id)
    }

    // Search-match dodging is one input to `overlay_layout` above; there is no
    // separate bottom-panel heuristic for the render path to disagree with.

    /// The height the find/block panel may use before the frame-size cap is applied.
    ///
    /// It is never more than half of the grid's frame, so the terminal it floats over
    /// keeps at least half of its rows in view, and never less than the header and
    /// one row of blocks, so a short frame still lists a command (R5).
    fn overlay_panel_height(metrics: Metrics, frame_height: f32) -> f32 {
        let cap = f32::from(metrics.scale(SEARCH_PANEL_MAX_HEIGHT))
            .clamp(SEARCH_PANEL_MAX_HEIGHT, SEARCH_PANEL_MAX_HEIGHT_CAP);
        let floor = f32::from(
            metrics.scale(spacing::TIGHT * 2.0 + spacing::HAIRLINE + BLOCK_ROW_HEIGHT)
                + metrics.hit_target(),
        );
        cap.min((frame_height / 2.0).max(floor))
    }

    /// Scaled logical pixel margins `(left, right, top, bottom)` around the terminal grid (R4).
    pub(super) fn grid_margins_px(&self, metrics: Metrics) -> (f32, f32, f32, f32) {
        let margins = self.style_config.padding.margins();
        (
            f32::from(metrics.space(margins.left)),
            f32::from(metrics.space(margins.right)),
            f32::from(metrics.space(margins.top)),
            f32::from(metrics.space(margins.bottom)),
        )
    }

    /// The grid frame's logical size, including the padding the absolute overlays
    /// are positioned within. A measured viewport is preferred because flex layout
    /// can leave a fraction of a row unused; the character grid is the first-frame
    /// fallback only.
    fn overlay_frame_size(&self, metrics: Metrics) -> (f32, f32) {
        let (left, right, top, bottom) = self.grid_margins_px(metrics);
        let horizontal = left + right;
        let vertical = top + bottom;
        if let Some(viewport) = self.viewport {
            // The viewport was measured under the bottom padding of the frame that
            // drew it, which is the failure hint's strip while the hint was shown.
            let vertical = self
                .failure_hint_strip
                .map_or(vertical, |strip| top + strip);
            (
                f32::from(viewport.size.width) + horizontal,
                f32::from(viewport.size.height) + vertical,
            )
        } else {
            (
                self.grid.cols as f32 * self.cell.width + horizontal,
                self.grid.rows as f32 * self.cell.height + vertical,
            )
        }
    }

    /// The visible row of the current find match, in the same coordinate space as
    /// the overlay frame's grid. History matches are revealed at the top; matches on
    /// the live screen stay on the row they already occupied.
    fn current_match_visible_row(&self) -> Option<f32> {
        if !self.search_open || self.search_error.is_some() {
            return None;
        }
        let hit = self.search_hits.get(self.search_at)?;
        let row = hit.line + i32::try_from(self.core.display_offset()).ok()?;
        (row >= 0 && row < self.grid.rows as i32).then_some(row as f32)
    }

    /// The first and last grid column the current find match paints, read through the
    /// same per-cell marks the row painting uses, so the overlay layout dodges exactly
    /// the rectangle that is highlighted. `None` means the span could not be mapped;
    /// the layout then treats the row conservatively as full width.
    fn current_match_columns(&self) -> Option<(usize, usize)> {
        let row = self.current_match_visible_row()? as usize;
        let snapshot = self.core.snapshot();
        let cells = &snapshot.rows.get(row)?.cells;
        let marks = self.row_search_matches(row, cells);
        let mut column = 0;
        let mut span: Option<(usize, usize)> = None;
        for (cell, mark) in cells.iter().zip(marks.iter()) {
            let width = cell.width.max(1);
            if *mark == Some(true) {
                span = Some(match span {
                    Some((first, _)) => (first, column + width - 1),
                    None => (column, column + width - 1),
                });
            }
            column += width;
        }
        span
    }

    /// Applies the pure overlay layout to this frame's real size and state.
    fn overlay_layout(
        &self,
        metrics: Metrics,
        panel_visible: bool,
        pill: Option<&ScrollPill>,
    ) -> OverlayLayout {
        let (width, height) = self.overlay_frame_size(metrics);
        let current_match_row = self.current_match_visible_row();
        // The horizontal span only decides where the scroll-to-bottom pill may sit,
        // so it is mapped only when the pill is part of the frame at all. The panel
        // spans the full width either way and reads the row exactly as before.
        let (margin_left, _margin_right, margin_top, _margin_bottom) =
            self.grid_margins_px(metrics);
        let pill_visible = !self.alternate_screen() && self.core.display_offset() != 0;
        let current_match_span = if pill_visible && current_match_row.is_some() {
            self.current_match_columns().map(|(first, last)| {
                let cell = self.cell.sanitized().width;
                (
                    margin_left + first as f32 * cell,
                    margin_left + (last + 1) as f32 * cell,
                )
            })
        } else {
            None
        };
        overlay_layout(OverlayLayoutInput {
            width,
            height,
            panel_visible,
            // The cap is deliberately conservative: the panel's own content is
            // measured only after paint, and feeding that measurement back here strands
            // a grown bar at the previous frame's smaller height. Bottom anchoring
            // already hugs the edge when the content is shorter than the cap.
            panel_height: Self::overlay_panel_height(metrics, height),
            panel_side: self.overlay_panel_side.get(),
            current_match_row,
            current_match_span,
            row_height: self.cell.height,
            grid_top: margin_top,
            pill_visible: !self.alternate_screen() && self.core.display_offset() != 0,
            // The pill asks for what its words, count and key measure; the layout
            // caps that at the frame, and the pill gives up pieces to fit what it
            // is handed instead of being cut by its own edge (R1).
            pill_width: pill.map_or(0.0, ScrollPill::natural_width),
            pill_height: f32::from(metrics.hit_target()),
            link_hint_visible: self
                .hovered_link
                .as_ref()
                .is_some_and(|link| link.kind == LinkKind::Osc8),
            link_hint_height: f32::from(metrics.hit_target()),
            failure_hint_visible: self.failure_hint_wanted(),
            failure_hint_height: Self::failure_hint_height(metrics),
            focus_mode: self.focus_mode.get(),
            focus_exit_height: f32::from(metrics.scale(FOCUS_EXIT_BAR_HEIGHT)),
            bottom_exit_height: f32::from(metrics.hit_target() + metrics.scale(spacing::TIGHT)),
            inset: f32::from(metrics.scale(spacing::SNUG)),
            narrow: width < f32::from(metrics.scale(OVERLAY_NARROW_PANE_WIDTH)),
        })
    }

    /// Whether the five filters fold into one drop-down: they do when their chips,
    /// measured in the weight the chosen one is drawn in, do not fit on one line of
    /// the panel (R5). No width is assumed per language; the words are measured.
    fn filters_fold(&self, window: &Window, metrics: Metrics, layout: OverlayLayout) -> bool {
        let Some(panel) = layout.panel else {
            return false;
        };
        let strings = self.locale.strings();
        let size = metrics.caption_size();
        let chip_edges =
            f32::from(metrics.scale(spacing::SNUG) * 2.0 + px(PILL_BORDER_WIDTH * 2.0));
        let gap = f32::from(metrics.scale(spacing::TIGHT));
        let chips: f32 = BLOCK_FILTERS
            .iter()
            .map(|filter| {
                caption_width_weighted(
                    window,
                    filter_name(*filter, strings),
                    size,
                    FontWeight::MEDIUM,
                ) + chip_edges
                    + LAYOUT_SLACK
            })
            .sum::<f32>()
            + gap * (BLOCK_FILTERS.len() - 1) as f32;
        let room = panel.width - f32::from(metrics.scale(spacing::TIGHT)) * 2.0;
        chips > room
    }

    /// The panel floating over the grid: the find bar and the command blocks (R1).
    ///
    /// The bar and the block list read one query, so a search means the same thing
    /// in both: the numbers come from the real scrollback, the rows from the blocks
    /// whose command or output matches with the same switches.
    fn block_overlay(
        &mut self,
        metrics: Metrics,
        layout: OverlayLayout,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if self.window_search.is_some() {
            self.start_window_query(cx);
        } else {
            self.refresh_listed_ids();
        }
        let strings = self.locale.strings();
        let frame = layout.panel.unwrap_or_default();
        let at_top = layout.panel_side == OverlayPanelSide::Top;
        let ringed = self.blocks_focused;
        let mut panel = div()
            .absolute()
            .when(ringed, |panel| {
                panel.shadow(vec![BoxShadow {
                    color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.4).into(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(SEARCH_FOCUS_HALO),
                }])
            })
            .when(at_top, |panel| panel.top(px(frame.y)).border_b_1())
            .when(!at_top, |panel| {
                panel.bottom(px(layout.panel_bottom_inset)).border_t_1()
            })
            .left(px(0.0))
            .right(px(0.0))
            // The bar grows with the text; the panel stops at the height the overlay
            // layout leaves after focus mode and the frame's own small size are counted.
            .max_h(px(frame.height))
            .flex()
            .flex_col()
            .id("terminal.blocks")
            .overflow_y_scroll()
            .track_scroll(&self.block_panel_scrolling.panel)
            .p(metrics.scale(spacing::TIGHT))
            .gap(metrics.scale(spacing::HAIRLINE))
            .bg(theme::swatch(shell_palette::CHROME))
            .border_color(theme::swatch(shell_palette::BORDER))
            .debug_selector(|| "terminal.blocks".to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .when(self.search_open, |panel| {
                panel.child(self.search_bar(metrics, cx))
            });
        if self.window_search.is_some() {
            return panel.child(self.window_results(metrics, cx));
        }
        // Rows belong to a working integration only: a failed one is reported by the
        // bar's note and nothing else, and classic mode draws no headerless rows (R2).
        if self.core.shows_command_blocks() {
            panel = panel
                .child(self.block_header(metrics, strings, viewport, cx))
                .child(self.block_rows_region(metrics, strings, cx));
            // The details are direct children of this height-capped scroll panel.
            // Keyboard focus can therefore ask the scroll handle for their real
            // child slot synchronously during prepaint; nesting them inside the row
            // region would make that slot invisible to the handle (R4).
            if let Some(id) = self.block_details {
                panel = if let Some(block) = self.core.command_block(id) {
                    let panel = panel
                        .child(self.block_details_view(&block, metrics, strings))
                        .child(
                            self.block_detail_actions_row(&block, metrics, !at_top, viewport, cx),
                        );
                    if let Some(output) = self.block_details_output_view(&block, metrics, strings) {
                        panel.child(output)
                    } else {
                        panel
                    }
                } else {
                    panel.child(self.gone_block_details_view(id, metrics, strings))
                };
            }
        }
        panel
    }

    /// What the block list shows under the header: the rows, the one reason an
    /// expression could not be read, or the empty state that names its cause (R2).
    fn block_rows_region(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let region = div()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(|| "terminal.blocks.region".to_owned());
        let Some(cached) = self.listed_ids.as_ref() else {
            return region;
        };
        let rows = match &cached.rows {
            // An unusable expression is not an empty list: the reason is drawn in the
            // expression engine's own words, the same way the find bar draws it, so a
            // broken pattern is never mistaken for "nothing ran" (R2).
            Err(failure) => {
                return region.child(
                    div()
                        .debug_selector(|| "terminal.blocks.error".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .child(SharedString::from(format!(
                            "{}: {}",
                            strings.terminal_search_invalid, failure.reason
                        ))),
                );
            }
            Ok(rows) => rows.clone(),
        };
        if rows.is_empty() {
            // Zero rows under a query or a filter say which condition keeps them out
            // and offer to drop both; zero rows under no conditions at all simply
            // have nothing to say yet (R2).
            let queried = !self.search_query.is_empty();
            let filtered = self.block_filter != BlockFilter::All;
            if !queried && !filtered {
                return region;
            }
            let filter_label = filter_name(self.block_filter, strings);
            let cause = match (queried, filtered) {
                (true, true) => crate::app::copy::fill(
                    strings.terminal_blocks_cause_both,
                    &[("query", &self.search_query), ("filter", filter_label)],
                ),
                (true, false) => crate::app::copy::fill(
                    strings.terminal_blocks_cause_query,
                    &[("query", &self.search_query)],
                ),
                _ => crate::app::copy::fill(
                    strings.terminal_blocks_cause_filter,
                    &[("filter", filter_label)],
                ),
            };
            let message =
                crate::app::copy::fill(strings.terminal_blocks_empty, &[("cause", &cause)]);
            return region.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "terminal.blocks.empty".to_owned())
                    .child(
                        div()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .child(SharedString::from(message)),
                    )
                    .child(
                        components::compact_button(
                            strings.terminal_blocks_clear,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .id("terminal.blocks.clear")
                        .debug_selector(|| "terminal.blocks.clear".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.clear_block_conditions(cx);
                            },
                        )),
                    ),
            );
        }

        // The rows are virtualized at one fixed height: the list element builds row
        // elements only for the range the viewport can show, so a thousand recorded
        // commands cost the frame of a handful (R5).
        let row_height = metrics.scale(BLOCK_ROW_HEIGHT);
        let count = rows.len();
        let list_height = (row_height * count as f32).min(metrics.scale(BLOCK_LIST_MAX_HEIGHT));
        let selected =
            (self.blocks_focused && self.blocks_part == BlocksPart::Rows).then_some(self.block_row);
        let details = self.block_details;
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        #[cfg(test)]
        let built = self.block_rows_built.clone();
        #[cfg(not(test))]
        let built: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>> = None;
        #[cfg(test)]
        let built = Some(built);
        let row_rows = rows.clone();
        let scroll = self.block_list_scroll.clone();
        let list = uniform_list("terminal.blocks.rows", count, move |range, _window, cx| {
            if let Some(counter) = &built {
                counter.fetch_add(range.len(), std::sync::atomic::Ordering::Relaxed);
            }
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                let Some(row) = row_rows.get(index) else {
                    continue;
                };
                // Only a row GPUI actually builds reads its command. The cached list
                // is metadata alone, so scrolling past hundreds of evicted or invisible
                // rows never copies their commands or retained output (R5).
                let command = weak
                    .read_with(cx, |pane, _| pane.command_for_visible_block_row(row.id))
                    .unwrap_or_default();
                items.push(block_row_element(
                    VisibleBlockRow {
                        row,
                        command,
                        selected: selected == Some(index),
                        details_open: details == Some(row.id),
                    },
                    row_height,
                    &weak,
                    metrics,
                    strings,
                ));
            }
            items
        })
        .track_scroll(scroll)
        .h(list_height)
        .w_full()
        .debug_selector(|| "terminal.blocks.rows".to_owned());
        region.child(
            div()
                .flex_none()
                .h(list_height)
                .w_full()
                .overflow_hidden()
                .child(list),
        )
    }

    /// The tombstone of details whose block has fallen out of the bounded book (R2).
    ///
    /// The copies are gone with the text, so they are not drawn as dead controls and
    /// the keyboard has no detail-action layer here. Rerun stays visible but disabled
    /// with the real reason: hiding the end of an open details view would look as if
    /// the panel itself had vanished.
    fn gone_block_details_view(
        &self,
        id: CommandBlockId,
        metrics: Metrics,
        strings: &crate::app::copy::Strings,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .pt(metrics.scale(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(shell_palette::BORDER))
            .debug_selector(move || format!("terminal.block.detail.{}", id.get()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "terminal.block.detail.status".to_owned())
                    .child(
                        components::compact_button_with_state(
                            strings.terminal_block_rerun,
                            components::Variant::Secondary,
                            components::ControlState::Disabled,
                            metrics,
                        )
                        .id("terminal.block.detail.rerun")
                        .debug_selector(|| "terminal.block.detail.rerun".to_owned()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "terminal.block.detail.rerun_reason".to_owned())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .child(SharedString::from(strings.terminal_rerun_gone.to_owned())),
                    ),
            )
    }

    /// The heading of one block's details: the full command, what is known about
    /// the end, and its duration. The actions and retained output are separate
    /// scroll-panel children so the focused action can be measured and reached (R2).
    ///
    /// The rerun lives in these details and nowhere else, so sending a command again
    /// always passes the reading of the whole command first. When it cannot run the
    /// button is drawn disabled with the reason beside it, not hidden: a control that
    /// vanishes teaches nothing.
    fn block_details_view(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        strings: &crate::app::copy::Strings,
    ) -> gpui::Div {
        let id = block.id;
        let status = block_status_label(block.status, strings);
        let tone = block_tone(block.status);
        // The same words as the row: "<1 ms" for a command too quick to time, and a
        // dash where no duration is known - a word would read as a measurement (R5).
        let duration = duration_label(block.duration);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .pt(metrics.scale(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(shell_palette::BORDER))
            .debug_selector(move || format!("terminal.block.detail.{}", id.get()))
            // The command in full, wrapped rather than cut: a rerun is decided here,
            // and a decision taken on a truncated command is taken on a lie (R2).
            .child(
                div()
                    .whitespace_normal()
                    .font_family(monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                    .debug_selector(|| "terminal.block.detail.command".to_owned())
                    .child(SharedString::from(block.command.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "terminal.block.detail.status".to_owned())
                    .child(components::chip(status, tone, metrics))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .debug_selector(|| "terminal.block.detail.duration".to_owned())
                            .child(SharedString::from(duration)),
                    ),
            )
    }

    /// The keyboard ring of the detail control the keyboard is on (ADR-6).
    fn detail_ring(selected: bool) -> Vec<BoxShadow> {
        if selected {
            vec![BoxShadow {
                color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.55).into(),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(SEARCH_FOCUS_HALO),
            }]
        } else {
            Vec::new()
        }
    }

    /// The details' actions on one wrapping line: run again, send to the assistant
    /// when it is on, and "More" for the copies and the note (R5).
    ///
    /// Two labelled buttons at most stand in the open details; the rest are one
    /// press away in the menu, which the keyboard reaches the same way. Run again is
    /// disabled with its reason beside it when it cannot run, not hidden.
    fn block_detail_actions_row(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        upward: bool,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = block.id;
        let strings = self.locale.strings();
        let rerun_reason = self.rerun_block_reason(id);
        let mut row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "terminal.block.detail.actions".to_owned());
        for (index, action) in self.detail_actions().into_iter().enumerate() {
            let selected = self.blocks_focused && self.blocks_part == BlocksPart::Detail(index);
            let ring = Self::detail_ring(selected);
            row = row.child(match action {
                DetailAction::Rerun => {
                    let button = components::compact_button_with_state(
                        "",
                        components::Variant::Secondary,
                        if rerun_reason.is_some() {
                            components::ControlState::Disabled
                        } else {
                            components::ControlState::Resting
                        },
                        metrics,
                    );
                    let control =
                        detail_action_button(button, strings.terminal_block_rerun, metrics)
                            .shadow(ring)
                            .id("terminal.block.detail.rerun")
                            .debug_selector(|| "terminal.block.detail.rerun".to_owned());
                    if rerun_reason.is_some() {
                        control.into_any_element()
                    } else {
                        control
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.run_detail_action(id, DetailAction::Rerun, cx);
                            }))
                            .into_any_element()
                    }
                }
                DetailAction::AskAi => {
                    let button =
                        components::compact_button("", components::Variant::Ghost, metrics);
                    detail_action_button(
                        button,
                        crate::app::copy::ai_for(self.locale).terminal_ask_block,
                        metrics,
                    )
                    .shadow(ring)
                    .id("terminal.block.detail.ask_ai")
                    .debug_selector(|| "terminal.block.detail.ask_ai".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.run_detail_action(id, DetailAction::AskAi, cx);
                    }))
                    .into_any_element()
                }
                DetailAction::Explain | DetailAction::Fix => {
                    let linkage =
                        crate::app::copy::terminal_linkage_ux::terminal_linkage_for(self.locale);
                    let (label, selector) = if action == DetailAction::Explain {
                        (linkage.failure_explain, "terminal.block.detail.explain")
                    } else {
                        (linkage.failure_fix, "terminal.block.detail.fix")
                    };
                    let button =
                        components::compact_button("", components::Variant::Ghost, metrics);
                    detail_action_button(button, label, metrics)
                        .shadow(ring)
                        .id(selector)
                        .debug_selector(move || selector.to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.run_detail_action(id, action, cx);
                        }))
                        .into_any_element()
                }
                DetailAction::More => self
                    .block_more_control(block, metrics, ring, upward, viewport, cx)
                    .into_any_element(),
            });
        }
        row.when_some(rerun_reason, |row, reason| {
            row.child(
                div()
                    .debug_selector(|| "terminal.block.detail.rerun_reason".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(SharedString::from(reason.to_owned())),
            )
        })
    }

    /// The details' "More" button and, while it is open, its menu: copy the command,
    /// the output or both, and save the block to a note (R5).
    ///
    /// The menu floats beside the button, above it when the panel rests on the bottom
    /// edge and below it when the panel is at the top, so it opens towards the grid
    /// rather than past the window.
    fn block_more_control(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        ring: Vec<BoxShadow>,
        upward: bool,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let button = components::icon_only_button(Icon::More, metrics)
            .shadow(ring)
            .id("terminal.block.detail.more")
            .debug_selector(|| "terminal.block.detail.more".to_owned())
            .tooltip(components::tooltip(ux.block_more))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.block_more_open = !this.block_more_open;
                cx.notify();
            }));
        let mut wrapper = div().relative().flex_none().child(button);
        if self.block_more_open {
            self.block_menus_drawn.set(BlockMenusDrawn {
                more: true,
                ..self.block_menus_drawn.get()
            });
            let menu = self.block_more_menu(block, metrics, cx);
            wrapper = wrapper.child(block_popover(
                "terminal.block.detail.more.backdrop",
                PopoverPlace {
                    right: true,
                    upward,
                },
                viewport,
                menu,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.block_more_open = false;
                    if matches!(this.blocks_part, BlocksPart::DetailMenu(_)) {
                        this.blocks_part = BlocksPart::Detail(this.detail_actions().len() - 1);
                    }
                    cx.notify();
                }),
                metrics,
            ));
        }
        wrapper
    }

    /// The card of the details' "More" menu.
    fn block_more_menu(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = block.id;
        let strings = self.locale.strings();
        let mut menu = components::menu_card("terminal.block.detail.more.menu", metrics);
        for (index, item) in self.detail_menu_items().into_iter().enumerate() {
            let (label, icon, selector) = match item {
                DetailMenuItem::CopyCommand => (
                    strings.terminal_block_copy_command,
                    Icon::Copy,
                    "terminal.block.detail.copy_command",
                ),
                DetailMenuItem::CopyOutput => (
                    if block.output_omitted {
                        strings.terminal_block_copy_output_retained
                    } else {
                        strings.terminal_block_copy_output
                    },
                    Icon::Copy,
                    "terminal.block.detail.copy_output",
                ),
                DetailMenuItem::CopyBoth => (
                    if block.output_omitted {
                        strings.terminal_block_copy_both_retained
                    } else {
                        strings.terminal_block_copy_both
                    },
                    Icon::Copy,
                    "terminal.block.detail.copy_both",
                ),
                DetailMenuItem::EditCommand => (
                    crate::app::copy::terminal_linkage_ux::terminal_linkage_for(self.locale)
                        .block_edit,
                    Icon::Pencil,
                    "terminal.block.detail.edit",
                ),
                DetailMenuItem::SaveNote => (
                    crate::app::copy::notes_for(self.locale).terminal_save_block,
                    Icon::File,
                    "terminal.block.detail.save_note",
                ),
            };
            let selected = self.blocks_focused && self.blocks_part == BlocksPart::DetailMenu(index);
            menu = menu.child(
                components::menu_entry_selected(
                    label,
                    selector,
                    Some(icon),
                    true,
                    false,
                    selected,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.run_detail_menu_item(id, item, cx);
                })),
            );
        }
        menu
    }

    /// The optional truncation note and retained output under a detail's command and
    /// actions. They are separate scroll-panel children so the action container above
    /// them remains the child the keyboard scrolls into view (R4).
    fn block_details_output_view(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        strings: &crate::app::copy::Strings,
    ) -> Option<gpui::Div> {
        if !block.output_omitted && block.output.is_empty() {
            return None;
        }
        let mut output = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE));
        if block.output_omitted {
            output = output.child(
                div()
                    .debug_selector(|| "terminal.block.detail.omitted".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(
                        strings.terminal_block_omitted.to_owned(),
                    )),
            );
        }
        if !block.output.is_empty() {
            output = output.child(
                div()
                    .id("terminal.block.detail.output")
                    .debug_selector(|| "terminal.block.detail.output".to_owned())
                    .flex_none()
                    .max_h(metrics.scale(BLOCK_OUTPUT_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .track_scroll(&self.block_output_scroll)
                    .whitespace_normal()
                    .font_family(monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                    .child(SharedString::from(block.output.clone())),
            );
        }
        Some(output)
    }

    /// The find bar: the query, where it is, and the switches that narrow it.
    ///
    /// Exactly one note is drawn beside the query — position and total, an empty
    /// result, or the reason an expression could not be read — so "nothing matched"
    /// and "this pattern is broken" never look alike, and an empty query says
    /// neither (R1). Each note is a sentence: it may shrink and wrap onto its own
    /// line instead of running past the pane (R4).
    fn search_bar(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let ux = crate::app::copy::ux_for(self.locale);
        let focused = self.search_focused;
        // The query field is the keyboard's part only until Tab moves on; its ring
        // and caret follow the part, not the bar (ADR-6).
        let query_active = focused && self.search_part == SearchPart::Query;
        // The part Tab put the keyboard on is drawn with the focus ring, so the
        // walk is visible on the control itself rather than only in the order (ADR-6).
        let part_ring = |part: SearchPart| -> Vec<BoxShadow> {
            if self.search_focused && self.search_part == part {
                vec![BoxShadow {
                    color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.55).into(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(SEARCH_FOCUS_HALO),
                }]
            } else {
                Vec::new()
            }
        };
        let inline_marked = if self.search_captures_keyboard() {
            self.marked.as_deref().filter(|text| !text.is_empty())
        } else {
            None
        };
        let empty_query = self.search_query.is_empty() && inline_marked.is_none();
        // The count, the empty result and the invalid-expression reason are whole
        // sentences. The reason for `a{2,1}` is wider than one pane of a sideways
        // split (354 px at the minimum window). A note that cannot shrink is drawn
        // past that pane's right edge, and the pane's `overflow_hidden` clips the
        // end of the reason where it cannot be read (R4). The line may be narrower
        // than its words and wraps there, the same way the key hint does.
        let note = match self.search_note() {
            SearchNote::Silent => None,
            SearchNote::Position { position, total } => Some(
                div()
                    .min_w_0()
                    .debug_selector(|| "terminal.search.position".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                    .child(SharedString::from(format!("{position} / {total}"))),
            ),
            SearchNote::Empty => Some(
                div()
                    .min_w_0()
                    .debug_selector(|| "terminal.search.empty".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(SharedString::from(strings.terminal_search_empty.to_owned())),
            ),
            // The last count stays readable, and the word and the in-flight mark say it
            // is not the current one yet (R5).
            SearchNote::Updating { position, total } => Some(
                div()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "terminal.search.updating".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                    .when(total > 0, |note| {
                        note.child(SharedString::from(format!("{position} / {total}")))
                    })
                    .child(components::loading_indicator(metrics))
                    .child(SharedString::from(
                        strings.terminal_search_updating.to_owned(),
                    )),
            ),
            SearchNote::Stale => Some(
                div()
                    .min_w_0()
                    .debug_selector(|| "terminal.window.stale".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(match self.locale {
                        Locale::Chinese => "原匹配已失效，按回车重新查找。",
                        Locale::English => "Match changed. Press Enter to search again.",
                    }),
            ),
            SearchNote::Evicted { position, total } => Some(
                div()
                    .min_w_0()
                    .debug_selector(|| "terminal.search.evicted".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(if total > 0 {
                        format!(
                            "{} \u{00B7} {position} / {total}",
                            strings.terminal_search_evicted
                        )
                    } else {
                        strings.terminal_search_evicted.to_owned()
                    })),
            ),
            SearchNote::Invalid(reason) => Some(
                div()
                    .min_w_0()
                    .debug_selector(|| "terminal.search.error".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .child(SharedString::from(format!(
                        "{}: {reason}",
                        strings.terminal_search_invalid
                    ))),
            ),
        };

        let accent = theme::swatch(shell_palette::ACCENT);
        // The placeholder is a sentence. A field that shrinks to a few letters and
        // then truncates cuts it through a word ("Search this te"), and the pane
        // has no other place that text is written (R4).
        let caption = metrics.caption_size();
        let proportional =
            crate::app::components::reserved_text_width(strings.terminal_search, caption);
        let mono = px(strings.terminal_search.chars().count() as f32
            * f32::from(caption)
            * shellune_terminal::MONOSPACE_ADVANCE_RATIO);
        let query_text_floor = proportional.max(mono);
        let query_field_floor = query_text_floor
            + metrics.scale(spacing::HAIRLINE) * 2.0
            + px(components::HAIRLINE_WIDTH * 2.0);
        let query_content = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w(if empty_query {
                query_text_floor
            } else {
                px(0.0)
            })
            .overflow_hidden()
            .debug_selector(|| "terminal.search.query".to_owned())
            .font_family(monospace_family())
            .text_size(metrics.caption_size())
            .child(div().flex_1().min_w_0().child(self.search_field.clone()))
            .when_some(inline_marked, |row, marked| {
                row.child(
                    div()
                        .flex_none()
                        .px(px(spacing::HALF))
                        .bg(theme::swatch_over(
                            shell_palette::SURFACE_SELECTED,
                            shell_palette::SURFACE,
                        ))
                        .border_b_1()
                        .border_color(accent)
                        .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                        .debug_selector(|| "terminal.search.composition".to_owned())
                        .child(SharedString::from(marked.to_owned())),
                )
            });
        let has_query_to_clear = !self.search_query.is_empty();
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            // The find bar is the densest bar of the terminal: its quiet buttons keep a
            // narrow padding and gap, so a pane of a split keeps the controls on two
            // lines (R4, token v2's 28 px compact height).
            .gap(metrics.scale(spacing::NARROW))
            .debug_selector(|| "terminal.search.bar".to_owned())
            .on_action(cx.listener(|this, _: &TerminalSearch, window, cx| {
                if !this.can_search() {
                    cx.propagate();
                    return;
                }
                this.toggle_search(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalCopy, window, cx| {
                if this.copy_selection_from_key(window, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &TerminalPaste, window, cx| {
                if cx.read_from_clipboard().is_none() {
                    cx.propagate();
                    return;
                }
                this.paste(window, cx);
                cx.stop_propagation();
            }))
            // The field the keys are going to says so, and says it twice: an accent
            // border with a soft ring while the bar holds the keyboard, a neutral one
            // once the terminal has it back, and the hint beside it names where the
            // keys go in words as well (R4).
            .child(
                div()
                    .id("terminal.search.field")
                    .flex()
                    .items_center()
                    .cursor_text()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        use gpui::EntityInputHandler as _;
                        let keystroke = &event.keystroke;
                        let modifiers = &keystroke.modifiers;
                        let key = keystroke.key.as_str();
                        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
                        let ctrl_only = modifiers.control && !modifiers.alt && !modifiers.platform;
                        let mac = crate::app::nav::Platform::current()
                            == crate::app::nav::Platform::MacOs;
                        let bar_alt =
                            modifiers.alt && !modifiers.platform && (!modifiers.control || mac);
                        let secondary_only = ((modifiers.control && !modifiers.platform)
                            || (modifiers.platform && !modifiers.control))
                            && !modifiers.alt;
                        let field_composing = this
                            .search_field
                            .update(cx, |field, cx| field.marked_text_range(window, cx))
                            .is_some();
                        if key == "escape" && plain {
                            if this.marked.is_none() && !field_composing {
                                this.close_search(window, cx);
                                cx.stop_propagation();
                            }
                            return;
                        }
                        if key == "enter" && plain && modifiers.shift {
                            this.previous_search_hit(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "up" | "down") && plain && this.window_search.is_some() {
                            this.step_window_result(if key == "up" { -1 } else { 1 }, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "k" && ctrl_only && !modifiers.shift {
                            this.search_field_kill_to_end(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "u" && ctrl_only && !modifiers.shift {
                            this.search_field_kill_to_start(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "e" && ctrl_only && !modifiers.shift {
                            this.search_field_move_to_end(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "backspace" | "w") && ctrl_only && !modifiers.shift {
                            this.search_field_delete_word_backward(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "left" | "right") && ctrl_only {
                            this.search_field_move_word(
                                key == "right",
                                modifiers.shift,
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                            return;
                        }
                        if key == "a" && mac && ctrl_only && !modifiers.shift {
                            this.search_field_select_all(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "c" && bar_alt && !modifiers.shift {
                            this.toggle_case_sensitive(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "r" && bar_alt && !modifiers.shift {
                            this.toggle_regex(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "w" && bar_alt && !modifiers.shift {
                            this.toggle_window_search(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if key == "c"
                            && secondary_only
                            && !modifiers.shift
                            && !this.search_field.read(cx).has_selection()
                        {
                            cx.stop_propagation();
                            return;
                        }
                        if matches!(key, "up" | "down" | "pageup" | "pagedown")
                            || (key == "l" && ctrl_only && !modifiers.shift)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.search_seed_selected = false;
                            this.focus_search_query(window, cx);
                            cx.notify();
                        }),
                    )
                    // The field takes the line's spare room up to a readable cap, so a
                    // query is not squeezed into the width of its placeholder while the
                    // controls sit far away. An empty field never goes below its
                    // placeholder, so that sentence is not cut through a word (R4).
                    .flex_1()
                    .h(metrics.hit_target())
                    .min_w(if empty_query {
                        query_field_floor
                    } else {
                        metrics.scale(SEARCH_QUERY_MIN_WIDTH)
                    })
                    .max_w(metrics.scale(SEARCH_FIELD_MAX_WIDTH).max(query_field_floor))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(shell_palette::SURFACE))
                    .border_1()
                    .border_color(if query_active {
                        accent
                    } else {
                        theme::swatch(shell_palette::BORDER_STRONG)
                    })
                    .when(query_active, |field| {
                        field.shadow(vec![BoxShadow {
                            color: theme::faded(accent, 0.22).into(),
                            offset: point(px(0.0), px(0.0)),
                            blur_radius: px(0.0),
                            spread_radius: px(SEARCH_FOCUS_HALO),
                        }])
                    })
                    .pl(metrics.scale(spacing::HAIRLINE))
                    .pr(if has_query_to_clear {
                        px(0.0)
                    } else {
                        metrics.scale(spacing::HAIRLINE)
                    })
                    .debug_selector(move || {
                        if focused {
                            "terminal.search.keyboard.bar".to_owned()
                        } else {
                            "terminal.search.keyboard.terminal".to_owned()
                        }
                    })
                    .child(query_content)
                    .when(has_query_to_clear, |field| {
                        field.child(
                            components::icon_only_button(Icon::Close, metrics)
                                .size(metrics.hit_target())
                                .shadow(part_ring(SearchPart::Clear))
                                .id("terminal.search.clear")
                                .debug_selector(|| "terminal.search.clear".to_owned())
                                .tooltip(components::tooltip(ux.field_clear))
                                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.clear_search_query(window, cx);
                                })),
                        )
                    }),
            );
        // The one thing the reader needs next to the field: which key ends the search, or
        // - once the terminal has the keyboard again - where their keys go. The rest of the
        // key map is in the tooltips of the controls it belongs to, so the bar is not a
        // line of instructions.
        //
        // A wrapped hint must never turn into a column of individual characters:
        // that pushes the actual switches below the panel in narrow splits.
        let compact = self.overlay_frame_size(metrics).0
            < f32::from(metrics.scale(SEARCH_COMPACT_BREAKPOINT));
        let hint = div()
            .min_w(metrics.scale(SEARCH_HINT_MIN_WIDTH))
            .flex_1()
            .truncate()
            .debug_selector(move || {
                if focused {
                    "terminal.search.keys".to_owned()
                } else {
                    "terminal.search.keys.terminal".to_owned()
                }
            })
            .text_size(metrics.caption_size())
            .text_color(if focused {
                theme::swatch(shell_palette::TEXT_MUTED)
            } else {
                theme::swatch(shell_palette::TEXT_SECONDARY)
            })
            .child(SharedString::from(
                if focused && compact {
                    if self.window_search.is_some() {
                        "↑↓ ↵"
                    } else {
                        "Esc"
                    }
                } else if focused && self.window_search.is_some() {
                    match self.locale {
                        Locale::Chinese => "↑↓ 选择 · Enter 定位",
                        Locale::English => "↑↓ Select · Enter Jump",
                    }
                } else if focused {
                    strings.terminal_search_keys
                } else {
                    strings.terminal_search_keyboard_terminal
                }
                .to_owned(),
            ));
        let with_key =
            |label: &'static str, key: &'static str| SharedString::from(format!("{label} ({key})"));
        // Two arrows, then the switches, then the hint, then the close: the arrows are the
        // verbs of a search, so they stand next to the count they move.
        bar = bar.when_some(note, |bar, note| bar.child(note)).child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(
                    components::icon_only_button(Icon::ChevronUp, metrics)
                        .shadow(part_ring(SearchPart::Previous))
                        .id("terminal.search.previous")
                        .debug_selector(|| "terminal.search.previous".to_owned())
                        .tooltip(components::tooltip(with_key(
                            strings.terminal_search_previous,
                            if self.window_search.is_some() {
                                "↑"
                            } else {
                                "Shift+Enter"
                            },
                        )))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.previous_search_hit(cx);
                        })),
                )
                .child(
                    components::icon_only_button(Icon::ChevronDown, metrics)
                        .shadow(part_ring(SearchPart::Next))
                        .id("terminal.search.next")
                        .debug_selector(|| "terminal.search.next".to_owned())
                        .tooltip(components::tooltip(with_key(
                            strings.terminal_search_next,
                            if self.window_search.is_some() {
                                "↓"
                            } else {
                                "Enter"
                            },
                        )))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.next_search_hit(cx);
                        })),
                ),
        );
        bar.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(
                    Self::search_switch(
                        "Aa",
                        with_key(strings.terminal_search_case, "Alt+C"),
                        self.search_options.case_sensitive,
                        metrics,
                        "terminal.search.case",
                        Self::toggle_case_sensitive,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Case)),
                )
                .child(
                    Self::search_switch(
                        ".*",
                        with_key(strings.terminal_search_regex, "Alt+R"),
                        self.search_options.regex,
                        metrics,
                        "terminal.search.regex",
                        Self::toggle_regex,
                        cx,
                    )
                    .shadow(part_ring(SearchPart::Regex)),
                ),
        )
        .child(
            components::segment(
                match self.locale {
                    Locale::Chinese => "当前窗口",
                    Locale::English => "This window",
                },
                self.window_search.is_some(),
                metrics,
            )
            .shadow(part_ring(SearchPart::Window))
            .id("terminal.search.window")
            .debug_selector(|| "terminal.search.window".into())
            .tooltip(components::tooltip(match self.locale {
                Locale::Chinese => "切换窗格或窗口查找 (Alt+W)",
                Locale::English => "Switch between pane and window search (Alt+W)",
            }))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_window_search(window, cx))),
        )
        .child(hint)
        .child(
            components::icon_only_button(Icon::Close, metrics)
                .shadow(part_ring(SearchPart::Close))
                .id("terminal.search.close")
                .debug_selector(|| "terminal.search.close".to_owned())
                .tooltip(components::tooltip(with_key(
                    strings.terminal_search_close,
                    "Esc",
                )))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_search(window, cx);
                })),
        )
    }

    /// One switch of the find bar.
    ///
    /// A square the size of its neighbours holding a short glyph (`Aa`, `.*`), as in an
    /// editor's find widget. Off it is quiet; on it sits on the accent tint with a thin
    /// accent edge, so the state is read from the control itself and not from colour
    /// alone. The full name and the key are in the tooltip (R3, R13). The identifier is
    /// also the debug selector, so a test clicks the same control a person does.
    fn search_switch(
        glyph: &'static str,
        tooltip: SharedString,
        on: bool,
        metrics: Metrics,
        id: &'static str,
        toggle: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let on_bg = theme::swatch(shell_palette::ACCENT_TINT);
        let on_hover = theme::swatch_over(shell_palette::SURFACE_HOVER, shell_palette::ACCENT_TINT);
        let on_border = theme::swatch(shell_palette::ACCENT);
        let on_text = theme::swatch(shell_palette::ACCENT_ON_TINT);
        let off_hover = theme::swatch_over(shell_palette::SURFACE_HOVER, shell_palette::CHROME);
        let off_text = theme::swatch(shell_palette::TEXT_SECONDARY);
        let off_hover_text = theme::swatch(shell_palette::TEXT_PRIMARY);
        let size = metrics.hit_target();
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .min_w(size)
            .h(size)
            .px(metrics.scale(spacing::NARROW))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .font_family(monospace_family())
            .text_size(metrics.caption_size())
            .cursor_pointer()
            .when(on, |pill| {
                pill.bg(on_bg)
                    .border_color(on_border)
                    .text_color(on_text)
                    .font_weight(FontWeight::MEDIUM)
                    .hover(move |style| style.bg(on_hover))
            })
            .when(!on, |pill| {
                pill.border_color(theme::clear())
                    .text_color(off_text)
                    .hover(move |style| style.bg(off_hover).text_color(off_hover_text))
            })
            .child(
                div()
                    .debug_selector(move || format!("{id}.{}", if on { "on" } else { "off" }))
                    .child(glyph),
            )
            .tooltip(components::tooltip(tooltip))
            .on_click(cx.listener(move |this, _event, _window, cx| toggle(this, cx)))
    }

    /// The block list's own header: the five filters as directly selectable
    /// switches (R2).
    ///
    /// The active one carries the accent edge, the tint and the heavier weight, so
    /// the current condition is read off the header itself rather than remembered;
    /// the keyboard's filter is ringed while the panel holds the keyboard. A panel too
    /// narrow for the five on one line folds them into one drop-down (R5).
    fn block_header(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "terminal.blocks.header".to_owned());
        if self.block_filters_folded.get() {
            header = header.child(self.block_filter_dropdown(metrics, strings, viewport, cx));
        } else {
            for (index, filter) in BLOCK_FILTERS.iter().enumerate() {
                let filter = *filter;
                let on = self.block_filter == filter;
                let ringed = self.blocks_focused
                    && self.blocks_part == BlocksPart::Filters
                    && self.block_filter_cursor == index;
                let on_bg = theme::swatch(shell_palette::ACCENT_TINT);
                let on_border = theme::swatch(shell_palette::ACCENT);
                let on_text = theme::swatch(shell_palette::ACCENT_ON_TINT);
                let key = match filter {
                    BlockFilter::All => "all",
                    BlockFilter::Running => "running",
                    BlockFilter::Unknown => "unknown",
                    BlockFilter::Failed => "failed",
                    BlockFilter::ExitedZero => "zero",
                };
                header = header.child(
                    div()
                        .id(SharedString::from(format!("terminal.blocks.filter.{key}")))
                        .debug_selector(move || format!("terminal.blocks.filter.{key}"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .min_h(metrics.hit_target())
                        .px(metrics.scale(spacing::SNUG))
                        .rounded(px(radius::MEDIUM))
                        .border_1()
                        .text_size(metrics.caption_size())
                        .cursor_pointer()
                        .when(on, |pill| {
                            pill.bg(on_bg)
                                .border_color(on_border)
                                .text_color(on_text)
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!on, |pill| {
                            pill.border_color(theme::clear())
                                .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                        })
                        .when(ringed, |pill| {
                            pill.shadow(vec![BoxShadow {
                                color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.55)
                                    .into(),
                                offset: point(px(0.0), px(0.0)),
                                blur_radius: px(0.0),
                                spread_radius: px(SEARCH_FOCUS_HALO),
                            }])
                        })
                        .child(
                            div()
                                .debug_selector(move || {
                                    format!(
                                        "terminal.blocks.filter.{key}.{}",
                                        if on { "on" } else { "off" }
                                    )
                                })
                                .child(filter_name(filter, strings)),
                        )
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.set_block_filter(filter, cx);
                        })),
                );
            }
        }
        // The rest of the current condition: an active query narrows the same rows,
        // so it is stated beside the filters rather than only inside the bar (R2).
        if !self.search_query.is_empty() {
            header = header.child(
                div()
                    .min_w_0()
                    .truncate()
                    .debug_selector(|| "terminal.blocks.condition".to_owned())
                    .font_family(monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(SharedString::from(self.search_query.clone())),
            );
        }
        header
    }

    /// The five filters folded into one drop-down for a narrow panel (R5): the chosen
    /// filter's name on a trigger, and while it is open the five as a menu whose
    /// commands are the same filters the chips apply.
    fn block_filter_dropdown(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let open = self.block_filter_menu_open;
        let ringed = self.blocks_focused && self.blocks_part == BlocksPart::Filters;
        let trigger = components::select_trigger(
            filter_name(self.block_filter, strings),
            None,
            open,
            true,
            components::TriggerShape::default(),
            metrics,
        )
        .when(ringed && !open, |trigger| {
            trigger.shadow(Self::detail_ring(true))
        })
        .id("terminal.blocks.filter")
        .debug_selector(|| "terminal.blocks.filter".to_owned())
        .tooltip(components::tooltip(ux.block_filter))
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.block_filter_menu_open = !this.block_filter_menu_open;
            this.block_filter_cursor = BLOCK_FILTERS
                .iter()
                .position(|filter| *filter == this.block_filter)
                .unwrap_or(0);
            cx.notify();
        }));
        let mut wrapper = div().relative().flex_none().min_w_0().child(trigger);
        if open {
            self.block_menus_drawn.set(BlockMenusDrawn {
                filters: true,
                ..self.block_menus_drawn.get()
            });
            let mut menu = components::menu_card("terminal.blocks.filter.menu", metrics);
            for (index, filter) in BLOCK_FILTERS.iter().copied().enumerate() {
                let selector = match filter {
                    BlockFilter::All => "terminal.blocks.filter.all",
                    BlockFilter::Running => "terminal.blocks.filter.running",
                    BlockFilter::Unknown => "terminal.blocks.filter.unknown",
                    BlockFilter::Failed => "terminal.blocks.filter.failed",
                    BlockFilter::ExitedZero => "terminal.blocks.filter.zero",
                };
                let chosen = self.block_filter == filter;
                let selected = self.blocks_focused
                    && self.blocks_part == BlocksPart::Filters
                    && self.block_filter_cursor == index;
                menu = menu.child(
                    components::menu_entry_selected(
                        filter_name(filter, strings),
                        selector,
                        chosen.then_some(Icon::Check),
                        true,
                        false,
                        selected,
                        metrics,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.block_filter_menu_open = false;
                        this.block_filter_cursor = index;
                        this.set_block_filter(filter, cx);
                        cx.notify();
                    })),
                );
            }
            wrapper = wrapper.child(block_popover(
                "terminal.blocks.filter.backdrop",
                PopoverPlace {
                    right: false,
                    upward: false,
                },
                viewport,
                menu,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.block_filter_menu_open = false;
                    cx.notify();
                }),
                metrics,
            ));
        }
        wrapper
    }

    /// An interactive proportional scrollbar along the right edge when history exists.
    fn scrollback_thumb(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        if self.alternate_screen() {
            return None;
        }
        let offset = self.core.display_offset();
        let history = self.core.history();
        // Drawn whenever there is history, at the bottom too: a bar that appeared only
        // after scrolling never told anyone there was anything above to scroll to.
        if history == 0 {
            return None;
        }
        let rows = self.grid.rows.max(1);
        let total = history + rows;
        let fraction = (rows as f32 / total as f32).clamp(0.08, 1.0);
        let progress = 1.0 - (offset as f32 / history as f32).clamp(0.0, 1.0);
        let top_pct = progress * (1.0 - fraction);
        let resting_ink = theme::faded(theme::swatch(shell_palette::TEXT_MUTED), 0.45);
        let active_ink = theme::faded(theme::swatch(shell_palette::TEXT_SECONDARY), 0.78);
        let dragging = self.scrollbar_drag;
        Some(
            div()
                .id("terminal.scrollbar.track")
                .group("terminal-scrollbar")
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(0.0))
                .w(px(SCROLL_TRACK_WIDTH))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        this.scrollbar_drag = true;
                        this.scrub_scrollbar(event.position.y, cx);
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(SCROLL_THUMB_INSET))
                        .top(gpui::relative(top_pct))
                        .h(gpui::relative(fraction))
                        .w(px(if dragging {
                            SCROLL_THUMB_HOVER_WIDTH
                        } else {
                            SCROLL_THUMB_WIDTH
                        }))
                        .rounded_full()
                        .bg(if dragging { active_ink } else { resting_ink })
                        .group_hover("terminal-scrollbar", move |style| {
                            style.w(px(SCROLL_THUMB_HOVER_WIDTH)).bg(active_ink)
                        })
                        .debug_selector(|| "terminal.scrollbar.thumb".to_owned()),
                ),
        )
    }

    /// The images on screen, in the three layers Kitty draws them in: under the
    /// cells' backgrounds, between the backgrounds and the text, and over the text
    /// (R4, R10). See [`ImageLayer`].
    ///
    /// Pixels are converted to the GPU's format once and kept by the buffer they
    /// live in, not by placement: a program that places one image many times gets
    /// one copy and one texture, so the terminal's limit on image memory holds for
    /// the converted copies too. Pixels no image on screen shows any more are let
    /// go here, texture included, so scrolling a long history of images does not
    /// keep them all. Sixel images and Kitty placements share the cache and the
    /// layers: a Sixel image is a placement with `z` 0 drawn at its own size.
    fn image_layers(&self, snapshot: &Snapshot, window: &mut Window) -> FrameImages {
        if snapshot.images.is_empty() {
            #[cfg(test)]
            self.painted_images.set(0);
            let mut cache = self.image_cache.borrow_mut();
            if !cache.is_empty() {
                for (_, image) in cache.drain() {
                    let _ = window.drop_image(image.render);
                }
            }
            return FrameImages::default();
        }
        let mut cache = self.image_cache.borrow_mut();
        let visible: std::collections::HashSet<usize> = snapshot
            .images
            .iter()
            .map(|image| image_key(&image.image))
            .collect();
        let gone: Vec<usize> = cache
            .keys()
            .filter(|key| !visible.contains(key))
            .copied()
            .collect();
        for key in gone {
            if let Some(image) = cache.remove(&key) {
                let _ = window.drop_image(image.render);
            }
        }
        #[cfg(test)]
        self.painted_images.set(snapshot.images.len());
        let mut frame = FrameImages::default();
        let mut under_backgrounds = Vec::new();
        let mut under_text = Vec::new();
        let mut over_text = Vec::new();
        for placement in image_placements(&snapshot.images, self.cell.sanitized()) {
            let visible = &snapshot.images[placement.index];
            let cached = cache
                .entry(image_key(&visible.image))
                .or_insert_with(|| CachedImage {
                    render: std::sync::Arc::new(render_image(&visible.image)),
                    source: visible.image.clone(),
                });
            debug_assert!(std::sync::Arc::ptr_eq(&cached.source, &visible.image));
            let image = cached.render.clone();
            match placement.layer {
                ImageLayer::UnderBackgrounds => under_backgrounds.push((placement.bounds, image)),
                ImageLayer::UnderText => under_text.push((placement.bounds, image)),
                ImageLayer::OverText => over_text.push((placement.bounds, image)),
            }
        }
        frame.under_backgrounds = image_layer(under_backgrounds, "terminal.images.under");
        frame.under_text = under_text;
        frame.over_text = image_layer(over_text, "terminal.images");
        frame
    }

    /// Where the last frame drew each image, relative to the grid's top left
    /// corner, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn image_origins_for_test(&self) -> Vec<gpui::Point<Pixels>> {
        let mut drawn = self.image_bounds_for_test();
        drawn.sort_by_key(|(_, _, index)| *index);
        drawn.into_iter().map(|(at, _, _)| at.origin).collect()
    }

    /// Each image of the frame in the order it is painted: where, relative to the
    /// grid's top left corner, whether under the text, and its place in the
    /// snapshot, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn image_bounds_for_test(&self) -> Vec<(Bounds<Pixels>, ImageLayer, usize)> {
        let images = self.core.snapshot().images;
        let mut placements = image_placements(&images, self.cell.sanitized());
        placements.sort_by_key(|placement| placement.layer);
        placements
            .into_iter()
            .map(|placement| (placement.bounds, placement.layer, placement.index))
            .collect()
    }

    /// Scrolls the history by `lines` (positive is back), for tests.
    #[cfg(test)]
    pub fn scroll_for_test(&mut self, lines: i32, cx: &mut Context<Self>) {
        self.core.scroll(lines);
        cx.notify();
    }

    /// How many images the last frame drew, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn painted_images_for_test(&self) -> usize {
        self.painted_images.get()
    }

    /// How many converted images the pane keeps, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn cached_images_for_test(&self) -> usize {
        self.image_cache.borrow().len()
    }

    /// How many placed images the terminal keeps, Sixel and Kitty, and how many
    /// Kitty images it keeps placed or not, for tests (R10).
    #[cfg(test)]
    #[must_use]
    pub fn stored_images_for_test(&self) -> (usize, usize) {
        (self.core.image_count(), self.core.kitty_image_count())
    }

    /// A small badge in the terminal's bar while its output is being logged, with the
    /// file in its tooltip (R3). It sits with the bar's tools, never over the grid.
    pub(crate) fn log_badge(&self, metrics: Metrics) -> Option<gpui::Stateful<gpui::Div>> {
        let (path, _format) = self.logging()?;
        let elapsed = self.log.as_ref()?.started.elapsed().as_secs();
        let ux = crate::app::copy::ux_for(self.locale);
        let path = path.display().to_string();
        Some(
            div()
                .id("terminal.log.indicator")
                .debug_selector(|| "terminal.log.indicator".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .px(metrics.scale(spacing::SNUG))
                .py(metrics.scale(spacing::HAIRLINE + 1.0))
                .rounded(px(theme::radius::LARGE))
                .bg(theme::swatch(shell_palette::RAISED))
                .border_1()
                .border_color(theme::swatch(shell_palette::BORDER_STRONG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                .child(
                    div()
                        .size(metrics.scale(spacing::NARROW))
                        .rounded_full()
                        .bg(theme::swatch(shell_palette::DANGER)),
                )
                .child(format!(
                    "{} {:02}:{:02}",
                    ux.terminal_log_indicator,
                    elapsed / 60,
                    elapsed % 60
                ))
                .tooltip(components::tooltip(SharedString::from(path))),
        )
    }

    /// The target of the OSC 8 link under the pointer, at the bottom left of the grid,
    /// so a person can read where a link goes before opening it (R1).
    fn link_target_hint(
        &self,
        metrics: Metrics,
        layout: OverlayLayout,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let link = self.hovered_link.as_ref()?;
        if link.kind != LinkKind::Osc8 {
            return None;
        }
        let frame = layout.link_hint?;
        Some(
            div()
                .id("terminal.link_target")
                .debug_selector(|| "terminal.link_target".to_owned())
                .absolute()
                .left(px(frame.x))
                .top(px(frame.y))
                .max_w(px(frame.width))
                .overflow_hidden()
                .px(metrics.scale(spacing::SNUG))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(theme::radius::LARGE))
                .bg(theme::swatch(shell_palette::RAISED))
                .border_1()
                .border_color(theme::swatch(shell_palette::BORDER_STRONG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                .whitespace_nowrap()
                .text_ellipsis()
                .child(link.url.clone()),
        )
    }

    /// The failed-command hint at the bottom of the grid (R2): which command failed,
    /// "Explain" and "Fix" that attach the block and ask at once, and a close button.
    /// Nothing is sent before one of the two is clicked.
    fn failure_hint_bar(
        &self,
        metrics: Metrics,
        layout: OverlayLayout,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if !self.failure_hint_shown() {
            return None;
        }
        let hint = self.failure_hint?;
        let frame = layout.failure_hint?;
        let linkage = crate::app::copy::terminal_linkage_ux::terminal_linkage_for(self.locale);
        let text = crate::app::copy::fill(
            linkage.failure_hint_text,
            &[("code", &hint.code.to_string())],
        );
        let id = hint.id;
        Some(
            div()
                .id("terminal.failure_hint")
                .debug_selector(|| "terminal.failure_hint".to_owned())
                .absolute()
                .left(px(frame.x))
                .top(px(frame.y))
                .w(px(frame.width))
                .h(px(frame.height))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .pl(metrics.scale(spacing::SNUG))
                .pr(metrics.scale(spacing::HALF))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(theme::radius::LARGE))
                .bg(theme::swatch(shell_palette::RAISED))
                .border_1()
                .border_color(theme::swatch(shell_palette::BORDER_STRONG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                // A click on the bar is the bar's, never a selection in the grid under it.
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex_none()
                        .size(metrics.scale(spacing::NARROW))
                        .rounded_full()
                        .bg(theme::swatch(shell_palette::DANGER)),
                )
                .child(
                    div()
                        .debug_selector(|| "terminal.failure_hint.text".to_owned())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(text)),
                )
                .child(
                    components::compact_button(
                        linkage.failure_explain,
                        components::Variant::Secondary,
                        metrics,
                    )
                    .flex_none()
                    .id("terminal.failure_hint.explain")
                    .debug_selector(|| "terminal.failure_hint.explain".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ask_ai_about_block(id, BlockAiIntent::Explain, cx);
                    })),
                )
                .child(
                    components::compact_button(
                        linkage.failure_fix,
                        components::Variant::Primary,
                        metrics,
                    )
                    .flex_none()
                    .id("terminal.failure_hint.fix")
                    .debug_selector(|| "terminal.failure_hint.fix".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.ask_ai_about_block(id, BlockAiIntent::Fix, cx);
                    })),
                )
                .child(
                    components::icon_only_button(Icon::Close, metrics)
                        .flex_none()
                        .id("terminal.failure_hint.close")
                        .debug_selector(|| "terminal.failure_hint.close".to_owned())
                        .tooltip(components::tooltip(SharedString::from(format!(
                            "{} (Esc)",
                            linkage.failure_dismiss
                        ))))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.dismiss_failure_hint(cx);
                        })),
                ),
        )
    }

    /// The return-to-bottom pill's text and the width of each step it can be drawn
    /// at, or `None` while the view is at the bottom (R1).
    ///
    /// The widths are shaped by the window's text system at the pill's text size, so
    /// the overlay layout reserves what the pill really needs in either language and
    /// at every text size, rather than a guess that a longer label outgrows.
    fn scroll_pill(&self, window: &Window, metrics: Metrics) -> Option<ScrollPill> {
        if self.alternate_screen() {
            return None;
        }
        let offset = self.core.display_offset();
        if offset == 0 {
            return None;
        }
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let words = if self.unseen_output {
            ux.jump_bottom_new
        } else {
            ux.jump_bottom
        };
        let lines = crate::app::copy::fill(ux.jump_bottom_lines, &[("lines", &offset.to_string())]);
        let shortcut = self.shortcuts.jump_bottom.clone();
        let size = metrics.caption_size();
        let measure = |text: &str| caption_width(window, text, size);
        let gap = f32::from(metrics.scale(PILL_GAP));
        let mut fixed = f32::from(
            metrics.scale(spacing::SNUG) * 2.0
                + px(PILL_BORDER_WIDTH * 2.0)
                + metrics.small_icon_size(),
        ) + LAYOUT_SLACK * 2.0;
        if self.unseen_output {
            fixed += f32::from(metrics.scale(spacing::NARROW)) + gap;
        }
        let count = measure(&lines);
        let with_words = |words: &str| fixed + gap + measure(words) + count;
        let no_shortcut = with_words(words);
        let full = match &shortcut {
            Some(shortcut) => no_shortcut + gap + measure(shortcut),
            None => no_shortcut,
        };
        Some(ScrollPill {
            words,
            short: ux.jump_bottom,
            lines,
            shortcut,
            unseen: self.unseen_output,
            widths: [full, no_shortcut, with_words(ux.jump_bottom)],
        })
    }

    /// A floating pill that shows how many lines above the live prompt the viewport is
    /// and returns to the bottom in one click.
    ///
    /// It is drawn at the step that fits the width the layout handed it: the key goes
    /// first, then the longer words, then the short words are cut. The arrow and the
    /// line count stay whole, so the pill is never cut by its own edge (R1).
    fn scroll_bottom_pill(
        &self,
        metrics: Metrics,
        layout: OverlayLayout,
        pill: Option<&ScrollPill>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let pill = pill?;
        let frame = layout.pill?;
        let step = pill.step(frame.width);
        let words = match step {
            PillStep::Full | PillStep::NoShortcut => pill.words,
            PillStep::Short | PillStep::Cut => pill.short,
        };
        // Whatever step is drawn, the tooltip says the whole sentence.
        let ux = crate::app::copy::ux_for(self.locale);
        let tooltip = crate::app::copy::fill(
            if pill.unseen {
                ux.terminal_jump_bottom_new
            } else {
                ux.terminal_jump_bottom
            },
            &[("lines", &self.core.display_offset().to_string())],
        );
        let unseen = pill.unseen;
        let hover = theme::swatch_over(shell_palette::SURFACE_HOVER, shell_palette::RAISED);
        let accent = theme::swatch(shell_palette::ACCENT);
        let shown = div()
            .id("terminal.scroll_bottom")
            .debug_selector(|| "terminal.scroll_bottom".to_owned())
            .absolute()
            // The right edge is anchored rather than the left, so the label's own
            // width decides how far the pill reaches into the grid while the layout's
            // inset decides where its right edge sits - the standard inset at rest,
            // further left when the current search match needed the corner (R4).
            .right(px(layout.pill_right_inset))
            .top(px(frame.y))
            .max_w(px(frame.width))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(metrics.scale(PILL_GAP))
            .min_h(metrics.hit_target())
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::HALF))
            .rounded(px(theme::radius::LARGE))
            .bg(theme::swatch(shell_palette::RAISED))
            .border_1()
            .border_color(if unseen {
                accent
            } else {
                theme::swatch(shell_palette::BORDER_STRONG)
            })
            .shadow(theme::Elevation::Overlay.shadows())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.reveal_input(cx);
            }))
            .tooltip(components::tooltip(tooltip))
            .when(unseen, |pill| {
                pill.child(
                    div()
                        .flex_none()
                        .size(metrics.scale(spacing::NARROW))
                        .rounded_full()
                        .bg(accent)
                        .debug_selector(|| "terminal.scroll_bottom.new_output".to_owned()),
                )
            })
            .child(div().flex_none().child(crate::app::icons::icon(
                Icon::ChevronDown,
                metrics.small_icon_size(),
                accent,
            )))
            // The words may be cut; the count after them may not. They are one piece
            // with no gap of its own, so the words read straight into the count.
            .child(
                div()
                    .flex()
                    .flex_shrink()
                    .min_w_0()
                    .items_center()
                    .child(
                        div()
                            .flex_shrink()
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| "terminal.scroll_bottom.words".to_owned())
                            .child(SharedString::from(words)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "terminal.scroll_bottom.lines".to_owned())
                            .child(SharedString::from(pill.lines.clone())),
                    ),
            )
            .when_some(
                pill.shortcut.clone().filter(|_| step == PillStep::Full),
                |shown, shortcut| {
                    shown.child(
                        div()
                            .flex_none()
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .debug_selector(|| "terminal.scroll_bottom.shortcut".to_owned())
                            .child(SharedString::from(shortcut)),
                    )
                },
            );
        Some(shown)
    }

    fn viewport(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let snapshot = self.core.snapshot();
        let focused = self.focus.is_focused(window);
        let weak = cx.entity().downgrade();
        let entity = cx.entity();
        let focus = self.focus.clone();
        let capture = weak.clone();
        let listener = move |bounds: Vec<Bounds<Pixels>>, window: &mut Window, cx: &mut App| {
            if let Some(bounds) = bounds.first()
                && weak
                    .update(cx, |pane, cx| {
                        let changed = pane.apply_viewport(*bounds, cx);
                        changed && pane.search_open
                    })
                    .unwrap_or(false)
            {
                window.defer(cx, |window, _cx| window.refresh());
            }
        };

        // The grid is laid out in the face its cells were measured in: drawn in the
        // interface font, every column after the first would drift from its cell.
        let mut rows = div()
            .flex()
            .flex_col()
            .absolute()
            .inset_0()
            .font(self.gpui_font())
            .debug_selector(|| "terminal.viewport".to_owned());
        // A terminal whose session is over keeps its last screen, but its cursor is
        // drawn as an outline that does not blink: nothing typed there reaches a
        // program, and a solid blinking block would say it does.
        let cursor_live = focused && self.state.accepts_input();
        // Images a program put under the cells' backgrounds are painted before the
        // rows, which paint only the backgrounds that differ from the canvas, so the
        // image shows through the rest. Images between the backgrounds and the text
        // are painted by each row they cross, after its backgrounds and before its
        // text; the rest after all the rows (R10).
        let images = self.image_layers(&snapshot, window);
        if let Some(layer) = images.under_backgrounds {
            rows = rows.child(layer);
        }
        for index in 0..snapshot.rows.len() {
            rows = rows.child(self.row(index, &snapshot, cursor_live, &images.under_text));
        }
        if let Some(layer) = images.over_text {
            rows = rows.child(layer);
        }
        if let Some(overlay) = self.composition_overlay(&snapshot) {
            rows = rows.child(overlay);
        } else if focused && let Some(cursor) = snapshot.cursor {
            let cell = self.cell.sanitized();
            if let Some(suffix) = self.history_completion() {
                rows = rows.child(
                    div()
                        .absolute()
                        .left(px(cursor.column as f32 * cell.width))
                        .top(px(cursor.row as f32 * cell.height))
                        .right_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .line_height(px(cell.height))
                        .text_size(px(self.font_size))
                        .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                        .debug_selector(|| "terminal.history-completion".to_owned())
                        .child(SharedString::from(suffix.to_owned())),
                );
            } else if let Some(candidate) = self
                .path_completion
                .candidates
                .get(self.path_completion.selected)
                && !candidate.insert_suffix.is_empty()
            {
                rows = rows.child(
                    div()
                        .absolute()
                        .left(px(cursor.column as f32 * cell.width))
                        .top(px(cursor.row as f32 * cell.height))
                        .right_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .line_height(px(cell.height))
                        .text_size(px(self.font_size))
                        .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                        .debug_selector(|| "terminal.path-completion.ghost".to_owned())
                        .child(SharedString::from(candidate.insert_suffix.clone())),
                );
            }
            if let Some(popup) = self.path_completion_overlay(&snapshot, cursor, cx) {
                rows = rows.child(popup);
            }
        }

        let link_hovered = self.hovered_link.is_some() && self.link_armed;
        div()
            .on_children_prepainted(listener)
            .id("terminal.viewport.surface")
            .flex_1()
            .relative()
            .min_h_0()
            .overflow_hidden()
            .bg(color_of(palette::BACKGROUND))
            .when(link_hovered, |el| el.cursor_pointer())
            .when(!link_hovered, |el| el.cursor_text())
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if !*hovered {
                    this.last_hover_position = None;
                    #[cfg(feature = "ui-capture")]
                    let fixture_hover = this.capture_link_hover;
                    #[cfg(not(feature = "ui-capture"))]
                    let fixture_hover = false;
                    if !fixture_hover && this.hovered_link.take().is_some() {
                        cx.notify();
                    }
                }
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &ModifiersChangedEvent, _window, cx| {
                    this.on_modifiers_changed(event, cx);
                },
            ))
            // The grid declares its own key context so the application's shortcuts
            // can step aside: inside a terminal Escape belongs to the program.
            .key_context(crate::app::TERMINAL_KEY_CONTEXT)
            .track_focus(&self.focus)
            .child(rows)
            .child(div().absolute().inset_0().child(canvas(
                move |bounds, _window, _cx| bounds,
                move |bounds, _prepaint, window, cx| {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                    // A selection drag follows the pointer and hears the release
                    // anywhere in the window, not only over the grid: the grid's own
                    // handlers only fire while it is hovered. The listeners are part
                    // of every frame, so the first motion after the press is heard
                    // even before the frame the press caused, and they do nothing
                    // unless this pane holds a drag.
                    let moved = capture.clone();
                    window.on_mouse_event(
                        move |event: &MouseMoveEvent, phase, _window, cx: &mut App| {
                            if phase == DispatchPhase::Bubble {
                                let _ = moved.update(cx, |pane, cx| pane.drag_moved(event, cx));
                            }
                        },
                    );
                    let released = capture.clone();
                    window.on_mouse_event(
                        move |event: &MouseUpEvent, phase, _window, cx: &mut App| {
                            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                                let _ =
                                    released.update(cx, |pane, cx| pane.drag_released(event, cx));
                            }
                        },
                    );
                },
            )))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    // A selection drag hears its release at the window.
                    this.release_reported(TerminalMouseButton::Left, event, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_middle_down(event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.release_reported(TerminalMouseButton::Middle, event, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.on_right_down(event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.release_reported(TerminalMouseButton::Right, event, cx);
                }),
            )
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                    this.drop_paths(paths.paths(), window, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                this.wake_cursor(cx);
                this.on_scroll(event, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            // The clipboard and search shortcuts are actions rather than key
            // branches, so the settings page can rebind or unbind them: an unbound
            // combination falls through to the program below.
            .on_action(cx.listener(|this, _: &TerminalSearch, window, cx| {
                // A floating owner spends the chord on itself first (ADR-5).
                if this.overlay_owns_keyboard() {
                    cx.stop_propagation();
                    return;
                }
                // A full-screen program owns the screen: its contents are not history
                // and must not be searched (R1). The bar refuses to open there itself,
                // so no other entry point can open one either, and the chord is the
                // program's key: it falls through instead of being swallowed, the way
                // ADR-4 hands a full-screen program every key it reads.
                if !this.can_search() {
                    cx.propagate();
                    return;
                }
                this.toggle_search(window, cx);
                cx.stop_propagation();
            }))
            // Copy and paste use the everyday Ctrl+C / Ctrl+V (⌘C / ⌘V). Copy only
            // takes the key while something is selected, and then drops the
            // highlight, so the next Ctrl+C is the program's interrupt again, as in
            // other terminals. With nothing to copy, the key falls through to the
            // program untouched - the one combination whose bytes are exactly what
            // the unbound key would send.
            .on_action(cx.listener(|this, _: &TerminalCopy, window, cx| {
                // A menu or the blocks panel owns every key while it is open: the
                // action dispatch runs before the key listener that would consume
                // the chord, so the guard has to live here (ADR-5).
                if this.overlay_owns_keyboard() {
                    cx.stop_propagation();
                    return;
                }
                if this.copy_selection_from_key(window, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &TerminalPaste, window, cx| {
                // The same ownership first: behind an open menu or the blocks panel
                // a paste would land in a shell the user cannot see (ADR-5).
                if this.overlay_owns_keyboard() {
                    cx.stop_propagation();
                    return;
                }
                // An empty clipboard has nothing to paste: the key is the program's
                // (Ctrl+V is "insert the next key literally" in a shell).
                if cx.read_from_clipboard().is_none() {
                    cx.propagate();
                    return;
                }
                this.paste(window, cx);
                cx.stop_propagation();
            }))
            // The keyboard path's own actions (ADR-4): they only change what the
            // window draws - nothing here writes to the program. Where they cannot
            // act - a full-screen program's screen, a blocks panel with no blocks -
            // the chord is spent rather than propagated: propagation would encode a
            // different key into the shell (Ctrl+Shift+M would arrive as Return),
            // and a combination the interface claimed must never reach the program
            // as input it did not type (R3).
            .on_action(cx.listener(|this, _: &TerminalJumpBottom, _window, cx| {
                if this.overlay_owns_keyboard() || this.alternate_screen() {
                    cx.stop_propagation();
                    return;
                }
                this.reveal_input(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalContextMenu, _window, cx| {
                // No menu over a floating layer: the key is spent on the owner, as
                // the physical menu key is (ADR-5).
                if this.overlay_owns_keyboard() || this.alternate_screen() || this.search_open {
                    cx.stop_propagation();
                    return;
                }
                this.open_context_menu_at_cursor(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalToolsMenu, _window, cx| {
                if this.overlay_owns_keyboard() || this.alternate_screen() {
                    cx.stop_propagation();
                    return;
                }
                if this.tools_in_session_menu() {
                    cx.propagate();
                    return;
                }
                this.open_tools_menu(cx);
                cx.stop_propagation();
            }))
            // The font keys work over every layer and in full-screen programs too: they
            // change how the grid is drawn, never what the program reads.
            .on_action(cx.listener(|this, _: &TerminalFontIncrease, _window, cx| {
                this.step_font_size(true, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalFontDecrease, _window, cx| {
                this.step_font_size(false, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalFontReset, _window, cx| {
                this.reset_font_size(cx);
                cx.stop_propagation();
            }))
            // The inline command generator (R3). Where it cannot open - the assistant
            // is off, a full-screen program owns the screen, the session is over -
            // the chord is not the interface's: it falls through to the key path
            // and reaches the program as the bytes it encodes (Ctrl+I is a Tab).
            .on_action(cx.listener(|this, _: &TerminalInlineAi, window, cx| {
                if this.overlay_owns_keyboard() && !this.inline_ai_open() {
                    cx.stop_propagation();
                    return;
                }
                if !this.inline_ai_available() {
                    cx.propagate();
                    return;
                }
                this.open_inline_ai(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &TerminalFocusBlocks, _window, cx| {
                if this.overlay_owns_keyboard()
                    || this.alternate_screen()
                    || this.window_search.is_some()
                {
                    cx.stop_propagation();
                    return;
                }
                if !this.core.shows_command_blocks() {
                    // Let the window open the workspace Command Blocks drawer (R4).
                    cx.propagate();
                    return;
                }
                this.enter_blocks(cx);
                cx.stop_propagation();
            }))
    }
}

/// A path as a POSIX shell reads it, in single quotes when it needs them.
#[must_use]
pub fn quote_posix_path(path: &str) -> String {
    let plain = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:,@%=~".contains(c));
    if plain {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// How a local shell reads a quoted path typed at its prompt (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellQuoting {
    /// A POSIX shell (sh, bash, zsh, fish, Git Bash): single quotes.
    Posix,
    /// A WSL distribution on Windows: the Windows path as WSL mounts it, in POSIX
    /// quotes (`C:\x` is `/mnt/c/x`, `\\wsl$\<distro>\x` is `/x`).
    Wsl,
    /// PowerShell: single quotes, a quote inside written twice.
    PowerShell,
    /// cmd, and any other Windows program: double quotes when needed.
    Cmd,
}

impl ShellQuoting {
    /// The quoting `shell` takes. On Windows the built-in and custom entries are told
    /// apart only by their program; WSL and Git Bash are POSIX shells everywhere, and
    /// WSL on Windows also sees Windows paths where it mounts them.
    #[must_use]
    pub fn for_shell(shell: &LocalShell, windows: bool) -> Self {
        match shell.kind() {
            LocalShellKind::Wsl { .. } if windows => Self::Wsl,
            LocalShellKind::Wsl { .. } | LocalShellKind::GitBash => Self::Posix,
            LocalShellKind::Builtin | LocalShellKind::Custom if windows => {
                let program = shell.program().trim().trim_matches('"');
                let file = program
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(program)
                    .to_ascii_lowercase();
                let stem = file.strip_suffix(".exe").unwrap_or(&file);
                match stem {
                    "pwsh" | "powershell" => Self::PowerShell,
                    "bash" | "sh" | "zsh" | "fish" | "wsl" => Self::Posix,
                    _ => Self::Cmd,
                }
            }
            LocalShellKind::Builtin | LocalShellKind::Custom => Self::Posix,
        }
    }
}

/// `path` as the shell that `quoting` names reads it, quoted only when it needs it (R5).
#[must_use]
pub fn quote_path_for_shell(path: &str, quoting: ShellQuoting) -> String {
    match quoting {
        ShellQuoting::Posix => quote_posix_path(path),
        ShellQuoting::Wsl => quote_posix_path(&wsl_path(path)),
        ShellQuoting::PowerShell => {
            let plain = !path.is_empty()
                && path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/\\._-:".contains(c));
            if plain {
                path.to_owned()
            } else {
                // PowerShell takes the typographic single quotes as quotes too.
                let mut quoted = String::with_capacity(path.len() + 2);
                quoted.push('\'');
                for c in path.chars() {
                    if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
                        quoted.push(c);
                    }
                    quoted.push(c);
                }
                quoted.push('\'');
                quoted
            }
        }
        ShellQuoting::Cmd => {
            let plain = !path.is_empty()
                && !path
                    .chars()
                    .any(|c| c.is_whitespace() || "&()[]{}^=;!'+,`~%<>|\"".contains(c));
            if plain {
                path.to_owned()
            } else {
                // A Windows path cannot hold `"`; one that does is typed without it.
                // cmd expands `%NAME%` even inside double quotes, so each `%` is typed
                // outside them and escaped: `"a"^%"b"`. The `%` that starts a name
                // then ends at a quote, which no variable holds, so nothing expands,
                // and the caret leaves a plain `%`. Backslashes right before a quote
                // are doubled, so a program reading its arguments the Windows way does
                // not take `\"` for a quote inside the path.
                let mut quoted = String::with_capacity(path.len() + 2);
                let mut backslashes = 0;
                let close = |quoted: &mut String, backslashes: usize| {
                    quoted.extend(std::iter::repeat_n('\\', backslashes));
                    quoted.push('"');
                };
                quoted.push('"');
                for c in path.chars().filter(|c| *c != '"') {
                    match c {
                        '\\' => {
                            backslashes += 1;
                            quoted.push(c);
                        }
                        '%' => {
                            close(&mut quoted, backslashes);
                            quoted.push_str("^%\"");
                            backslashes = 0;
                        }
                        _ => {
                            backslashes = 0;
                            quoted.push(c);
                        }
                    }
                }
                close(&mut quoted, backslashes);
                quoted
            }
        }
    }
}

/// A Windows path as WSL sees it: a drive is mounted under `/mnt/<letter>`, and a
/// path into the distribution itself (`\\wsl$\<distro>\...` or
/// `\\wsl.localhost\<distro>\...`) is that path inside it. Anything else is kept.
#[must_use]
pub fn wsl_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = path[2..].replace('\\', "/");
        let rest = rest.trim_start_matches('/');
        let drive = (bytes[0] as char).to_ascii_lowercase();
        return if rest.is_empty() {
            format!("/mnt/{drive}")
        } else {
            format!("/mnt/{drive}/{rest}")
        };
    }
    let unified = path.replace('\\', "/");
    let lower = unified.to_ascii_lowercase();
    for prefix in ["//wsl$/", "//wsl.localhost/"] {
        if lower.starts_with(prefix) {
            let after = &unified[prefix.len()..];
            return match after.find('/') {
                Some(slash) => after[slash..].to_owned(),
                None => "/".to_owned(),
            };
        }
    }
    path.to_owned()
}

/// A Kitty graphics command, `ESC _ G <control> ; <base64 of payload> ESC \`, as a
/// program writes it (R10). The tests and the capture scenario draw Kitty images
/// through the bytes a real program sends; the application only ever reads them.
#[cfg(any(test, feature = "ui-capture"))]
#[must_use]
pub fn kitty_image_command(control: &str, payload: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = format!("\x1b_G{control};").into_bytes();
    for chunk in payload.chunks(3) {
        let bytes = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let group = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        for position in 0..4 {
            if position <= chunk.len() {
                let sextet = (group >> (18 - 6 * position)) & 0x3f;
                out.push(ALPHABET[sextet as usize]);
            } else {
                out.push(b'=');
            }
        }
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// Where one image of a frame is drawn (R4, R10).
#[derive(Clone, Copy, Debug)]
struct ImagePlacement {
    /// Its place in the snapshot's images.
    index: usize,
    /// Relative to the grid's top left corner, at the size it is shown at.
    bounds: Bounds<Pixels>,
    /// Which of the cells' layers it is drawn among.
    layer: ImageLayer,
}

/// Where an image is drawn among a cell's layers, by its Kitty `z` (R10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImageLayer {
    /// Under the cells' backgrounds (`z` below -1,073,741,824): it shows only
    /// where a cell has the default background.
    UnderBackgrounds,
    /// Over the cells' backgrounds and under their text (any other negative `z`).
    UnderText,
    /// Over the text (`z` 0 and above, and every Sixel image).
    OverText,
}

impl ImageLayer {
    /// The lowest `z` drawn over the cells' backgrounds: Kitty's `INT32_MIN / 2`,
    /// -1,073,741,824.
    const BACKGROUND_Z: i32 = i32::MIN / 2;

    /// The layer of an image placed with `z`.
    #[must_use]
    pub fn of(z: i32) -> Self {
        if z < Self::BACKGROUND_Z {
            Self::UnderBackgrounds
        } else if z < 0 {
            Self::UnderText
        } else {
            Self::OverText
        }
    }
}

/// An image converted for drawing, with where it is drawn (R10).
type PlacedRenderImage = (Bounds<Pixels>, std::sync::Arc<gpui::RenderImage>);

/// The images of one frame, by layer (R10).
#[derive(Default)]
struct FrameImages {
    /// Painted before the rows.
    under_backgrounds: Option<gpui::Div>,
    /// Painted by each row they cross, between its backgrounds and its text.
    under_text: Vec<PlacedRenderImage>,
    /// Painted after the rows.
    over_text: Option<gpui::Div>,
}

/// Pixels converted for drawing, kept while an image on screen shows them (R4).
struct CachedImage {
    /// The pixels it was made from. Held so the buffer's address, the cache key,
    /// cannot pass to other pixels while the entry lives.
    source: std::sync::Arc<shellune_terminal::sixel::SixelImage>,
    render: std::sync::Arc<gpui::RenderImage>,
}

/// The cache key of an image's pixels: the buffer they live in. The terminal gives
/// every placement of one image the same buffer, and a cropped placement a buffer
/// of its own, so the key tells apart exactly the pixels that differ (R10).
fn image_key(pixels: &std::sync::Arc<shellune_terminal::sixel::SixelImage>) -> usize {
    std::sync::Arc::as_ptr(pixels).addr()
}

/// Where each image goes, in paint order: lower `z` first, and images with the same
/// `z` in the order the program placed them (R10).
///
/// An image starts at its cell, moved by the offset inside the cell a Kitty program
/// asked for, and covers the size the terminal worked out - its own for a Sixel
/// image, the cells asked for when a Kitty program gave columns or rows.
fn image_placements(
    images: &[shellune_terminal::VisibleImage],
    cell: CellSize,
) -> Vec<ImagePlacement> {
    let mut placements: Vec<ImagePlacement> = images
        .iter()
        .enumerate()
        .map(|(index, image)| ImagePlacement {
            index,
            bounds: Bounds::new(
                point(
                    px(image.column as f32 * cell.width + image.cell_offset.0 as f32),
                    px(image.row as f32 * cell.height + image.cell_offset.1 as f32),
                ),
                gpui::size(
                    px(image.display_size.0 as f32),
                    px(image.display_size.1 as f32),
                ),
            ),
            layer: ImageLayer::of(image.z_index),
        })
        .collect();
    placements.sort_by_key(|placement| images[placement.index].z_index);
    placements
}

/// One layer of images, laid over the rows from the grid's own top left corner: in
/// the rows' flow it would start below the last row and every image would land a
/// whole grid lower than its cells.
fn image_layer(placed: Vec<PlacedRenderImage>, selector: &'static str) -> Option<gpui::Div> {
    if placed.is_empty() {
        return None;
    }
    Some(
        div()
            .absolute()
            .inset_0()
            .debug_selector(move || selector.to_owned())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (at, image) in placed {
                            let target = Bounds::new(bounds.origin + at.origin, at.size);
                            let _ = window.paint_image(
                                target,
                                gpui::Corners::default(),
                                image,
                                0,
                                false,
                            );
                        }
                    },
                )
                .absolute()
                .inset_0(),
            ),
    )
}

/// The part of each image between the cells' backgrounds and their text that falls
/// in row `index`, painted inside the row after its backgrounds (R10).
///
/// Each row clips the images it crosses to its own band, at the device pixels its
/// backgrounds are snapped to, so an image several rows tall is drawn whole, one
/// band per row, each over that row's backgrounds and under its text.
fn row_image_layer(
    index: usize,
    row_height: f32,
    images: &[PlacedRenderImage],
) -> Option<gpui::Div> {
    let top = px(index as f32 * row_height);
    let bottom = px((index + 1) as f32 * row_height);
    let crossing: Vec<PlacedRenderImage> = images
        .iter()
        .filter(|(at, _)| at.top() < bottom && at.bottom() > top)
        .cloned()
        .collect();
    if crossing.is_empty() {
        return None;
    }
    Some(
        div()
            .absolute()
            .inset_0()
            .debug_selector(move || format!("terminal.row.{index}.images"))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let scale = window.scale_factor();
                        let band_top = device_pixel(bounds.origin.y, scale);
                        let band_bottom = device_pixel(bounds.origin.y + bounds.size.height, scale);
                        let band = gpui::ContentMask {
                            bounds: Bounds::new(
                                point(bounds.origin.x, band_top),
                                gpui::size(bounds.size.width, band_bottom - band_top),
                            ),
                        };
                        // The grid's top left corner, from this row's.
                        let grid = point(bounds.origin.x, bounds.origin.y - top);
                        window.with_content_mask(Some(band), |window| {
                            for (at, image) in crossing {
                                let target = Bounds::new(grid + at.origin, at.size);
                                let _ = window.paint_image(
                                    target,
                                    gpui::Corners::default(),
                                    image,
                                    0,
                                    false,
                                );
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            ),
    )
}

/// A decoded image in the GPU's pixel order (BGRA), for drawing (R4).
fn render_image(image: &shellune_terminal::sixel::SixelImage) -> gpui::RenderImage {
    let mut bgra = image.rgba.clone();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    gpui::RenderImage::from_bgra(
        gpui::size(
            gpui::DevicePixels(i32::try_from(image.width).unwrap_or(i32::MAX)),
            gpui::DevicePixels(i32::try_from(image.height).unwrap_or(i32::MAX)),
        ),
        std::sync::Arc::from(bgra),
    )
}

/// The name a new log is offered under (R3): `<label>-YYYYMMDD-HHMMSSZ.log`.
///
/// The label keeps letters, digits, `-`, `_` and `.`; anything else (a path
/// separator, a colon, a space) becomes `_`, so a host such as `root@db:2222` cannot
/// name a directory or a drive. The time is UTC, marked with `Z`.
#[must_use]
pub fn default_log_name(label: &str, now_unix: u64) -> String {
    let mut source: String = label
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = source.trim_matches(|ch| ch == '.' || ch == '_').to_owned();
    source = if trimmed.is_empty() {
        "session".to_owned()
    } else {
        // Reserve bytes for the UTC timestamp, unique suffix and extension.
        trimmed[..trimmed.floor_char_boundary(192)]
            .chars()
            .take(64)
            .collect()
    };
    // "2026-11-27 03:15 UTC" -> "202611270315", then the seconds.
    let minutes: String = crate::app::hosts::format_unix(now_unix)
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let (date, time) = minutes.split_at(minutes.len().min(8));
    format!("{source}-{date}-{time}{:02}Z.log", now_unix % 60)
}

/// The terminal palette as concrete RGB entries, snapshotted for one pane.
fn shown_palette(appearance: theme::Appearance) -> ShownPalette {
    let scheme = match appearance {
        theme::Appearance::Dark => theme::TerminalScheme::Dark,
        theme::Appearance::Light => theme::TerminalScheme::Light,
    };
    shown_palette_for_scheme(scheme, appearance)
}

fn rgb_from_u32(value: u32) -> Rgb {
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

/// Builds the OSC 4/10/11/12 palette snapshot for a configured terminal theme.
pub(crate) fn shown_palette_for_scheme(
    scheme: theme::TerminalScheme,
    window_appearance: theme::Appearance,
) -> ShownPalette {
    let pal = scheme.palette(window_appearance);
    ShownPalette::from_theme(
        rgb_from_u32(pal.foreground),
        rgb_from_u32(pal.background),
        rgb_from_u32(pal.cursor),
        pal.ansi.map(rgb_from_u32),
    )
}

/// A terminal core that answers colour queries with the palette this pane draws.
///
/// The cell the font size implies is the core's cell from the start, so an image
/// or a `CSI 14 t` / `CSI 16 t` answer before the first frame - a pane in a tab not
/// on screen draws none - is measured in this pane's cells, not the core's default
/// (R10). The first frame replaces it with the measured cell.
fn new_core(
    grid: GridSize,
    scrollback: usize,
    terminal_appearance: theme::Appearance,
    font_size: f32,
) -> TerminalCore {
    let mut core = TerminalCore::new(grid.cols, grid.rows, scrollback);
    let cell = CellSize::for_font_size(font_size);
    core.set_cell_pixels(cell.width, cell.height);
    core.set_shown_palette(shown_palette(terminal_appearance));
    core.set_default_cursor_style(shellune_terminal::CursorStyle {
        shape: CursorShape::Block,
        blinking: true,
    });
    // Every command of at least the shortest threshold a user can choose is reported
    // with its text; the window compares it with the threshold actually chosen (R2).
    core.set_long_command_threshold(Some(Duration::from_secs(u64::from(
        crate::app::workspace::MIN_LONG_COMMAND_SECS,
    ))));
    core
}

/// `value` moved to the nearest whole device pixel at `scale`, so two shapes that meet
/// there share the pixel instead of each half-covering it.
fn device_pixel(value: Pixels, scale: f32) -> Pixels {
    if scale <= 0.0 {
        return value;
    }
    px((f32::from(value) * scale).round() / scale)
}

#[cfg(test)]
mod device_pixel_tests {
    use super::device_pixel;
    use gpui::px;

    #[test]
    fn a_line_height_lands_on_whole_device_pixels_at_every_scale() {
        // 14px text at 1.25 is a 17.5 line: 26.25 device pixels at 150%, which left
        // cracks between rows; snapped, it is 26 device pixels.
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let snapped = f32::from(device_pixel(px(17.5), scale)) * scale;
            assert!(
                (snapped - snapped.round()).abs() < 1e-4,
                "{scale}: {snapped} device pixels"
            );
        }
        assert_eq!(device_pixel(px(17.5), 1.5), px(26.0 / 1.5));
        // A scale the platform failed to report leaves the value alone.
        assert_eq!(device_pixel(px(17.5), 0.0), px(17.5));
    }
}

fn color_of(color: Rgb) -> gpui::Rgba {
    let value = u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b);
    gpui::rgb(theme::terminal_color(value))
}

/// The background a cell paints over the canvas, or `None` when it shows the canvas.
fn cell_background(cell: &RenderedCell, canvas: gpui::Rgba) -> Option<gpui::Rgba> {
    if cell.selected {
        // The selection is resolved in the active terminal theme's own palette.
        return Some(gpui::rgb(theme::terminal_selection_color()));
    }
    let background = color_of(cell.background);
    (background != canvas).then_some(background)
}

/// The least APCA lightness contrast (|Lc|) text keeps against its background, and
/// dimmed text.
///
/// Lc 45 is APCA's floor for text that must still be read (it sits about where WCAG's
/// 3:1 does for mid-tones, but is fair to dark backgrounds, where WCAG overstates
/// contrast); Lc 30 is its floor for any text at all, which dimmed text is allowed to
/// sink to. The palettes themselves are tuned well above these, so the floor only
/// moves colours a program picked for the other kind of terminal.
const TEXT_CONTRAST_FLOOR: f32 = 45.0;
const DIM_CONTRAST_FLOOR: f32 = 30.0;

/// Whether a cell's text is drawn in the dimmed ink (R4): a program asked for dim
/// text, or the session is over and the cell is neither selected nor a search hit.
fn cell_dimmed(dim: bool, ended: bool, selected: bool, search_hit: Option<bool>) -> bool {
    dim || (ended && !selected && search_hit.is_none())
}

/// The colour a character is drawn in.
///
/// Dim text is mixed towards its background. Then, like the minimum-contrast
/// option of other terminals, a colour too close to its background is moved away
/// from it until it reads: programs choose colours for one kind of terminal, and a
/// grey meant for a dark one vanishes on a light one. A colour equal to its
/// background is left alone, since a program that hides text on purpose does so.
fn ink(foreground: gpui::Rgba, background: gpui::Rgba, dim: bool) -> gpui::Rgba {
    if foreground == background {
        return foreground;
    }
    let foreground = if dim {
        mix(foreground, background, 0.4)
    } else {
        foreground
    };
    let floor = if dim {
        DIM_CONTRAST_FLOOR
    } else {
        TEXT_CONTRAST_FLOOR
    };
    if apca(foreground, background).abs() >= floor {
        return foreground;
    }
    // Towards black on a light background, towards white on a dark one: whichever
    // end can reach the floor at all, preferring the one away from the background.
    let black = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let white = gpui::Rgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let target = if apca(black, background).abs() >= apca(white, background).abs() {
        black
    } else {
        white
    };
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..12 {
        let middle = (low + high) / 2.0;
        if apca(mix(foreground, target, middle), background).abs() >= floor {
            high = middle;
        } else {
            low = middle;
        }
    }
    mix(foreground, target, high)
}

/// `from` moved `amount` of the way to `to`.
fn mix(from: gpui::Rgba, to: gpui::Rgba, amount: f32) -> gpui::Rgba {
    let blend = |a: f32, b: f32| a + (b - a) * amount;
    gpui::Rgba {
        r: blend(from.r, to.r),
        g: blend(from.g, to.g),
        b: blend(from.b, to.b),
        a: from.a,
    }
}

/// APCA screen luminance (SAPC 0.0.98G), with the soft clamp for near-black.
fn apca_luminance(color: gpui::Rgba) -> f32 {
    let y = 0.212_672_9 * color.r.max(0.0).powf(2.4)
        + 0.715_152_2 * color.g.max(0.0).powf(2.4)
        + 0.072_175 * color.b.max(0.0).powf(2.4);
    if y > 0.022 {
        y
    } else {
        y + (0.022 - y).powf(1.414)
    }
}

/// APCA lightness contrast of `text` on `background`, about -108 to 106.
///
/// Positive is dark text on a light background, negative light text on a dark one.
fn apca(text: gpui::Rgba, background: gpui::Rgba) -> f32 {
    let (text, background) = (apca_luminance(text), apca_luminance(background));
    if (background - text).abs() < 0.0005 {
        return 0.0;
    }
    if background > text {
        let s = (background.powf(0.56) - text.powf(0.57)) * 1.14;
        if s < 0.1 { 0.0 } else { (s - 0.027) * 100.0 }
    } else {
        let s = (background.powf(0.65) - text.powf(0.62)) * 1.14;
        if s > -0.1 { 0.0 } else { (s + 0.027) * 100.0 }
    }
}

/// How a stretch of text is drawn.
#[derive(Clone, Copy, PartialEq)]
struct TextStyle {
    ink: gpui::Rgba,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

/// Text waiting to be drawn from `start`.
struct TextRun {
    glyphs: RunGlyphs,
    style: TextStyle,
    /// What a ligature may not join across: the background under the cells and
    /// whether the run is the cursor's cell (R9).
    bond: RunBond,
    start: usize,
    end: usize,
}

/// The part of a cell a ligature has to agree on to join it with its neighbour.
///
/// With ligatures on, a run is shaped as a whole, so `->` half under a selection or
/// with the cursor on its `>` would be drawn as one glyph straddling two states.
/// Ending the run where the background changes (selection, search hits, coloured
/// cells) and around the cursor's cell keeps every one of those marks on whole
/// characters. With ligatures off the bond is not consulted and runs stay as long
/// as their style allows.
#[derive(Clone, Copy, PartialEq)]
struct RunBond {
    background: gpui::Rgba,
    cursor: bool,
}

/// ASCII shares the grid font's advance. Fallback faces and combining marks
/// are shaped per cell, then centered in the columns the terminal assigned.
enum RunGlyphs {
    Ascii(String),
    Centered(Vec<(SharedString, usize)>),
}

impl RunGlyphs {
    fn is_ascii(&self) -> bool {
        matches!(self, Self::Ascii(_))
    }

    fn push(&mut self, text: &str, columns: usize) {
        match self {
            Self::Ascii(run) => run.push_str(text),
            Self::Centered(cells) => cells.push((
                SharedString::from(std::sync::Arc::<str>::from(text)),
                columns,
            )),
        }
    }
}

/// Cells of one drawn shape waiting to be drawn, as one piece when they tile.
struct ShapeRun {
    character: char,
    shape: glyphs::Shape,
    ink: gpui::Rgba,
    start: usize,
    end: usize,
}

fn flush_text(
    run: &mut Option<TextRun>,
    pieces: &mut Vec<gpui::Div>,
    cell: CellSize,
    font_size: f32,
    row: usize,
) {
    let Some(run) = run.take() else {
        return;
    };
    let style = run.style;
    let start = run.start;
    let mut piece = div()
        .debug_selector(move || format!("terminal.text.{row}.{start}"))
        .absolute()
        .top_0()
        .left(px(run.start as f32 * cell.width))
        .h(px(cell.height))
        .text_size(px(font_size))
        .line_height(px(cell.height))
        .text_color(style.ink)
        .font_weight(if style.bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        });
    if style.italic {
        piece = piece.italic();
    }
    if style.underline {
        piece = piece.underline();
    }
    if style.strike {
        piece = piece.line_through();
    }
    pieces.push(match run.glyphs {
        RunGlyphs::Ascii(text) => piece.child(SharedString::from(text)),
        RunGlyphs::Centered(cells) => {
            let layer = canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    let text_style = window.text_style();
                    // Match the grid and the old flex layout: snap each cell's origin
                    // and its centered text offset separately to physical pixels.
                    let scale = window.scale_factor();
                    let snap = |value: Pixels| (value * scale).round() / scale;
                    let row_left = bounds.left() - snap(px(start as f32 * cell.width));
                    let mut column = start;
                    for (text, columns) in cells {
                        let width = px(columns as f32 * cell.width);
                        let run = text_style.to_run(text.len());
                        let line =
                            window
                                .text_system()
                                .shape_line(text, px(font_size), &[run], None);
                        let left = row_left + snap(px(column as f32 * cell.width));
                        let offset = snap((width - line.width.ceil()) / 2.0);
                        let origin = point(left + offset, bounds.top());
                        let _ = line.paint(origin, px(cell.height), window, cx);
                        column += columns;
                    }
                },
            )
            .size_full();
            piece
                .w(px((run.end - run.start) as f32 * cell.width))
                .child(layer)
        }
    });
}

fn flush_shapes(
    run: &mut Option<ShapeRun>,
    pieces: &mut Vec<gpui::Div>,
    cell: CellSize,
    stroke: f32,
    row: usize,
) {
    let Some(run) = run.take() else {
        return;
    };
    let start = run.start;
    let left = run.start as f32 * cell.width;
    let width = (run.end - run.start) as f32 * cell.width;
    let height = cell.height;
    let ink = run.ink;
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
        div()
            .debug_selector(move || format!("terminal.shape.{row}.{start}"))
            .absolute()
            .left(px(x0))
            .top(px(y0))
            .w(px((x1 - x0).max(1.0)))
            .h(px((y1 - y0).max(1.0)))
            .bg(ink)
    };
    match run.shape {
        glyphs::Shape::Fill { rects, alpha } => {
            for part in rects.into_iter().flatten() {
                pieces.push(
                    rect(
                        left + part.left * width,
                        part.top * height,
                        left + part.right * width,
                        part.bottom * height,
                    )
                    .opacity(alpha),
                );
            }
        }
        glyphs::Shape::Lines(arms) => {
            // The centre of the cell; for a joined run, of its first and last cells.
            let centre_x = (left + cell.width / 2.0).round();
            let last_centre_x = (left + width - cell.width / 2.0).round();
            let centre_y = (height / 2.0).round();
            let thickness = |weight: glyphs::Weight| match weight {
                glyphs::Weight::Heavy => stroke * 2.0,
                _ => stroke,
            };
            // A double arm is two lines `gap` either side of the centre. Where
            // double arms meet, each line stops at the line it joins instead of
            // crossing it, as a drawn frame would: the outer lines meet at the
            // outer corner and the inner ones at the inner corner.
            let gap = stroke * 1.5;
            let double = |weight: glyphs::Weight| weight == glyphs::Weight::Double;
            let vertical_double = double(arms.up) || double(arms.down);
            let horizontal_double = double(arms.left) || double(arms.right);
            // Left arm: from the left edge to the centre.
            match arms.left {
                glyphs::Weight::None => {}
                glyphs::Weight::Double => {
                    for (y, joins_double) in [
                        (centre_y - gap, double(arms.up)),
                        (centre_y + gap, double(arms.down)),
                    ] {
                        let end = if joins_double {
                            last_centre_x - gap
                        } else {
                            last_centre_x + gap
                        };
                        pieces.push(rect(
                            left,
                            y - stroke / 2.0,
                            end + stroke / 2.0,
                            y + stroke / 2.0,
                        ));
                    }
                }
                weight => {
                    let t = thickness(weight);
                    let end = if vertical_double {
                        last_centre_x - gap
                    } else {
                        last_centre_x
                    } + t / 2.0;
                    pieces.push(rect(left, centre_y - t / 2.0, end, centre_y + t / 2.0));
                }
            }
            // Right arm: from the centre to the right edge.
            match arms.right {
                glyphs::Weight::None => {}
                glyphs::Weight::Double => {
                    for (y, joins_double) in [
                        (centre_y - gap, double(arms.up)),
                        (centre_y + gap, double(arms.down)),
                    ] {
                        let start = if joins_double {
                            centre_x + gap
                        } else {
                            centre_x - gap
                        };
                        pieces.push(rect(
                            start - stroke / 2.0,
                            y - stroke / 2.0,
                            left + width,
                            y + stroke / 2.0,
                        ));
                    }
                }
                weight => {
                    let t = thickness(weight);
                    let start = if vertical_double {
                        centre_x + gap
                    } else {
                        centre_x
                    } - t / 2.0;
                    pieces.push(rect(
                        start,
                        centre_y - t / 2.0,
                        left + width,
                        centre_y + t / 2.0,
                    ));
                }
            }
            // Up arm: from the top edge to the centre.
            match arms.up {
                glyphs::Weight::None => {}
                glyphs::Weight::Double => {
                    for (x, joins_double) in [
                        (centre_x - gap, double(arms.left)),
                        (centre_x + gap, double(arms.right)),
                    ] {
                        let end = if joins_double {
                            centre_y - gap
                        } else {
                            centre_y + gap
                        };
                        pieces.push(rect(
                            x - stroke / 2.0,
                            0.0,
                            x + stroke / 2.0,
                            end + stroke / 2.0,
                        ));
                    }
                }
                weight => {
                    let t = thickness(weight);
                    let end = if horizontal_double {
                        centre_y - gap
                    } else {
                        centre_y
                    } + t / 2.0;
                    pieces.push(rect(centre_x - t / 2.0, 0.0, centre_x + t / 2.0, end));
                }
            }
            // Down arm: from the centre to the bottom edge.
            match arms.down {
                glyphs::Weight::None => {}
                glyphs::Weight::Double => {
                    for (x, joins_double) in [
                        (centre_x - gap, double(arms.left)),
                        (centre_x + gap, double(arms.right)),
                    ] {
                        let start = if joins_double {
                            centre_y + gap
                        } else {
                            centre_y - gap
                        };
                        pieces.push(rect(
                            x - stroke / 2.0,
                            start - stroke / 2.0,
                            x + stroke / 2.0,
                            height,
                        ));
                    }
                }
                weight => {
                    let t = thickness(weight);
                    let start = if horizontal_double {
                        centre_y + gap
                    } else {
                        centre_y
                    } - t / 2.0;
                    pieces.push(rect(centre_x - t / 2.0, start, centre_x + t / 2.0, height));
                }
            }
        }
        glyphs::Shape::Arc(arc) => {
            let centre_x = (left + cell.width / 2.0).round();
            let centre_y = (height / 2.0).round();
            let half = stroke / 2.0;
            let right_edge = left + width;
            let radius = px((cell.width / 2.0).min(height / 2.0));
            let border = px(stroke);
            let corner = |x0: f32, y0: f32, x1: f32, y1: f32| {
                div()
                    .absolute()
                    .left(px(x0.round()))
                    .top(px(y0.round()))
                    .w(px((x1 - x0).round().max(1.0)))
                    .h(px((y1 - y0).round().max(1.0)))
                    .border_color(ink)
            };
            pieces.push(match arc {
                glyphs::Arc::DownRight => {
                    corner(centre_x - half, centre_y - half, right_edge, height + half)
                        .border_t(border)
                        .border_l(border)
                        .rounded_tl(radius)
                }
                glyphs::Arc::DownLeft => {
                    corner(left - half, centre_y - half, centre_x + half, height + half)
                        .border_t(border)
                        .border_r(border)
                        .rounded_tr(radius)
                }
                glyphs::Arc::UpLeft => corner(left - half, -half, centre_x + half, centre_y + half)
                    .border_b(border)
                    .border_r(border)
                    .rounded_br(radius),
                glyphs::Arc::UpRight => corner(centre_x - half, -half, right_edge, centre_y + half)
                    .border_b(border)
                    .border_l(border)
                    .rounded_bl(radius),
            });
        }
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_search_window(window);
        if self.alternate_screen() && self.search_field.read(cx).focus_handle().is_focused(window) {
            window.focus(&self.focus);
        }
        if self.search_open {
            if self.search_seed_selected
                && self.search_field.read(cx).focus_handle().is_focused(window)
            {
                self.search_seed_selected = false;
                let weak = cx.entity().downgrade();
                let mac = crate::app::nav::Platform::current() == crate::app::nav::Platform::MacOs;
                let chord = if mac { "cmd-a" } else { "ctrl-a" };
                window.defer(cx, move |window, app| {
                    let should_select = weak.upgrade().is_some_and(|pane| {
                        let pane = pane.read(app);
                        pane.search_open
                            && pane
                                .search_field
                                .read(app)
                                .focus_handle()
                                .is_focused(window)
                    });
                    if should_select && let Ok(select_all) = gpui::Keystroke::parse(chord) {
                        let _ = window.dispatch_keystroke(select_all, app);
                        let _ = weak.update(app, |pane, cx| {
                            pane.sync_search_selection_from_field(window, cx);
                        });
                    }
                });
            }
            self.sync_search_selection_from_field(window, cx);
        }
        // The frame around the grid, the bar under it and the overlays all follow the
        // window's text size: larger text means larger captions, padding and pointer
        // targets rather than a find bar frozen at 100%. Widths and heights are not
        // scaled blindly, though - the bar folds tools into its menu when the pane is
        // narrow (R3), and `overlay_layout` caps and places the floating controls so
        // they remain inside a 720x480 window instead of being pushed past it (R4).
        let metrics = theme::metrics();
        let tools = Metrics::default();
        // The advance width comes from the font the window actually resolved, so
        // the grid matches what is drawn even when the platform substitutes a face.
        let previous_cell = self.cell;
        let cell = self.measure_cell(window);
        if cell != previous_cell
            && let Some(bounds) = self.viewport
        {
            self.resize_grid(bounds.size, cx);
        }
        if self.hovered_link.is_some() {
            self.refresh_hovered_link();
        }
        let focused = self.focus.is_focused(window);
        self.drive_cursor_blink(focused, window, cx);

        let focus_mode = self.focus_mode.get();
        if focus_mode {
            *self.session_slot.borrow_mut() = None;
            self.bar_has_slot.set(false);
        }
        let show_blocks =
            !self.alternate_screen() && (self.search_open || self.core.shows_command_blocks());
        let pill = self.scroll_pill(window, metrics);
        // The frame's height is read under the padding the viewport was measured
        // with; only then does this frame decide whether the failure hint takes its
        // strip under the grid, which the padding below gives up or gives back. The
        // viewport measured after this frame resizes the grid like any pane resize.
        let (_, frame_height) = self.overlay_frame_size(metrics);
        let overlay_layout = self.overlay_layout(metrics, show_blocks, pill.as_ref());
        self.failure_hint_strip = overlay_layout.failure_hint.and_then(|_| {
            failure_hint_strip(
                frame_height,
                Self::failure_hint_height(metrics),
                f32::from(metrics.scale(spacing::SNUG)),
                focus_mode,
                f32::from(metrics.hit_target()),
            )
        });
        let (grid_left, grid_right, grid_top, grid_bottom_default) = self.grid_margins_px(metrics);
        let grid_bottom = px(self.failure_hint_strip.unwrap_or(grid_bottom_default));
        self.overlay_panel_side.set(overlay_layout.panel_side);
        if show_blocks {
            self.block_filters_folded
                .set(self.filters_fold(window, metrics, overlay_layout));
        }
        // Build the floating children before the frame: each uses the one layout
        // decision above, and building them here keeps the render borrow simple.
        let scroll_bottom = self.scroll_bottom_pill(metrics, overlay_layout, pill.as_ref(), cx);
        let link_target = self.link_target_hint(metrics, overlay_layout);
        let failure_hint = self.failure_hint_bar(metrics, overlay_layout, cx);
        let inline_ai = self.inline_ai_card(metrics, cx);
        let viewport_size = window.viewport_size();
        self.block_menus_drawn.set(BlockMenusDrawn::default());
        let block_panel = if show_blocks {
            Some(theme::enter(
                self.block_overlay(metrics, overlay_layout, viewport_size, cx),
                "terminal.blocks.enter",
                theme::Enter::Rise,
            ))
        } else {
            None
        };
        self.forget_undrawn_block_layers();
        // The pane's own chrome - the status line, the find bar, the menu - is drawn in
        // the terminal's palette, so a dark terminal in a light window is dark to its
        // edges. The window's palette comes back after. The paste confirmation is not
        // here any more: it is a window-level dialog, so the terminal behind it cannot
        // be typed into while an answer is pending (R17).
        let window_appearance = theme::appearance();
        theme::set_appearance(theme::terminal_appearance());
        let banner = self.status_banner();
        let corner_mark = self.corner_mark.borrow_mut().take();
        let show_serial_strip = !focus_mode
            || !self.state.accepts_input()
            || self
                .serial
                .as_ref()
                .is_some_and(|serial| serial.note().is_some());
        let pane = div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .relative()
            // Why the session ended stands above the grid it ended on, not over it: the
            // grid moves down and keeps its last screen (ADR-6).
            .children(banner)
            // Where the login script is, with its Cancel, stands above the grid too (R3).
            .children(self.login_strip(tools, cx))
            // A transfer inside the stream says what it does and how to stop it (R8).
            .children(self.inband_strip(tools, cx))
            // Segmented line-by-line snippet sending progress and Stop button (R6).
            .children(self.line_sender_strip(tools, cx))
            .child(
                // A margin inside the frame keeps the first column off the border; the
                // grid itself is measured inside it, so no cell is lost to the margin.
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .debug_selector(move || {
                        if focus_mode {
                            "terminal.chrome.focus".to_owned()
                        } else {
                            "terminal.chrome.regular".to_owned()
                        }
                    })
                    // A breathing margin, wider at the start of a line than at its
                    // end where the scrollback thumb lives: text that touches the frame
                    // reads as cramped, not as more room.
                    .pl(px(grid_left))
                    .pr(px(grid_right))
                    .pt(px(grid_top))
                    .pb(grid_bottom)
                    .bg(color_of(palette::BACKGROUND))
                    .child(self.viewport(window, cx))
                    .children(self.scrollback_thumb(cx))
                    .children(scroll_bottom)
                    .children(link_target)
                    .children(failure_hint)
                    .children(block_panel)
                    .children(inline_ai)
                    // Laid over the grid's frame, not the pane: a banner above the grid
                    // pushes the mark down with the grid instead of being covered by it.
                    .children(corner_mark),
            )
            // A serial line states itself above the bar: its device, its settings and
            // the two send habits are what a person changes while the session runs, and
            // a port that would not open says why here instead of drawing a terminal
            // that is not connected (R21).
            .when(show_serial_strip, |pane| {
                pane.when_some(self.serial_strip(tools, cx), |pane, strip| {
                    pane.child(strip.when(focus_mode, |strip| {
                        strip.pr(metrics.hit_target() + metrics.scale(spacing::LOOSE))
                    }))
                })
            })
            .when(!focus_mode && !self.workbench_bar_managed.get(), |pane| {
                pane.child(self.bar(metrics, cx))
            })
            .children(self.context_menu(window, cx))
            // The tools menu is drawn in focus mode too: the keyboard shortcut opens
            // it there, and a menu whose keys are answered must be the menu the user
            // sees - an invisible owner would swallow every key it walks (ADR-5).
            .children(self.more_menu(window, cx));
        theme::set_appearance(window_appearance);
        pane
    }
}

/// One line about the serial port list, in the words the situation needs (R21).
///
/// Three situations are kept apart on purpose: a list that could not be read, an
/// answer with no ports in it, and a list that simply does not hold the saved device.
/// They have different next steps, and drawing them as one sentence would send a user
/// to plug in a cable when the device service is what needs looking at - or would make
/// a device the record names look attached because something else is.
pub(crate) fn ports_line(serial: &SerialPane, locale: Locale) -> String {
    let strings = locale.strings();
    let ports = serial.ports();
    match ports {
        // Nothing is claimed before the system has been asked.
        PortScan::NotAsked => String::new(),
        PortScan::Failed(reason) => {
            format!("{}: {reason}", strings.serial_ports_failed)
        }
        PortScan::Ready(_) if ports.is_empty_machine() => {
            format!(
                "{} - {}",
                strings.serial_ports_empty, strings.serial_ports_hint
            )
        }
        PortScan::Ready(_) => {
            let shown = ports.labels().join(", ");
            let mut line = format!("{}: {shown}", strings.serial_ports_attached);
            // The saved device is matched by its exact name, never by resemblance: a
            // COM3 that is gone is not satisfied by a COM30 that is present.
            if crate::app::serial::DeviceChoice::of(ports, serial.device())
                == crate::app::serial::DeviceChoice::Missing
            {
                line.push_str(" - ");
                line.push_str(strings.serial_ports_missing);
                line.push_str(", ");
                line.push_str(strings.serial_ports_hint);
            }
            line
        }
    }
}
/// The width `text` takes on one line at `size`, shaped by the window's own text
/// system in the face the pane's chrome is drawn in, rounded up so the line is never
/// cut by a fraction of a pixel (R1, R5).
fn caption_width(window: &Window, text: &str, size: Pixels) -> f32 {
    caption_width_weighted(window, text, size, FontWeight::NORMAL)
}

/// [`caption_width`] in a given weight: a chosen filter is drawn heavier.
fn caption_width_weighted(window: &Window, text: &str, size: Pixels, weight: FontWeight) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut style = window.text_style();
    style.font_weight = weight;
    let run = style.to_run(text.len());
    f32::from(
        window
            .text_system()
            .layout_line(text, size, &[run], None)
            .width
            .ceil(),
    )
}

/// A menu floating beside the panel control that opened it, over a backdrop that
/// closes it when the pointer presses anywhere else (R5).
///
/// The anchor is a point at one corner of the control's wrapper, so the menu opens
/// beside the control wherever the panel has scrolled it; the window keeps it inside
/// by switching sides when there is no room.
fn block_popover(
    backdrop: &'static str,
    place: PopoverPlace,
    viewport: gpui::Size<Pixels>,
    menu: gpui::Div,
    close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    metrics: Metrics,
) -> gpui::Div {
    let corner = match (place.upward, place.right) {
        (true, true) => gpui::Corner::BottomRight,
        (true, false) => gpui::Corner::BottomLeft,
        (false, true) => gpui::Corner::TopRight,
        (false, false) => gpui::Corner::TopLeft,
    };
    let gap = metrics.scale(spacing::HAIRLINE);
    let anchor = div()
        .absolute()
        .w(px(0.0))
        .h(px(0.0))
        .when(place.right, |anchor| anchor.right_0())
        .when(!place.right, |anchor| anchor.left_0())
        .when(place.upward, |anchor| anchor.top_0())
        .when(!place.upward, |anchor| anchor.bottom_0());
    anchor
        .child(
            gpui::deferred(
                gpui::anchored().position(gpui::Point::default()).child(
                    div()
                        .id(backdrop)
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .on_any_mouse_down(move |event, window, cx| {
                            cx.stop_propagation();
                            close(event, window, cx);
                        }),
                ),
            )
            .with_priority(3),
        )
        .child(
            gpui::deferred(
                gpui::anchored()
                    .anchor(corner)
                    .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .occlude()
                            .when(place.upward, |card| card.pb(gap))
                            .when(!place.upward, |card| card.pt(gap))
                            .child(menu),
                    ),
            )
            .with_priority(4),
        )
}

/// A filter's name in the pane's language.
fn filter_name(filter: BlockFilter, strings: &crate::app::copy::Strings) -> &'static str {
    match filter {
        BlockFilter::All => strings.terminal_filter_all,
        BlockFilter::Running => strings.terminal_filter_running,
        BlockFilter::Unknown => strings.terminal_filter_unknown,
        BlockFilter::Failed => strings.terminal_filter_failed,
        BlockFilter::ExitedZero => strings.terminal_filter_zero,
    }
}

/// One row of the virtualized block list (R2, R5).
///
/// A row is the status mark and its text, the one-line command summary, the known
/// duration and the details entry - nothing more: the copy and rerun actions live
/// in the details, where the whole command is read before it is copied or sent
/// again. The row itself and its details entry are the same toggle, so the pointer
/// has one target rather than two that disagree.
///
/// The click goes through the weak entity because the virtualized list builds rows
/// outside the render borrow; the action is the same `toggle_block_details` the
/// keyboard's Enter activates, so the two paths cannot diverge (ADR-5).
fn block_row_element(
    visible: VisibleBlockRow<'_>,
    row_height: Pixels,
    weak: &WeakEntity<TerminalPane>,
    metrics: Metrics,
    strings: &crate::app::copy::Strings,
) -> gpui::Stateful<gpui::Div> {
    let VisibleBlockRow {
        row,
        command,
        selected,
        details_open,
    } = visible;
    let id = row.id;
    let status = block_status_label(row.status, strings);
    let tone = block_tone(row.status);
    let duration = duration_label(row.duration);
    let command = if command.is_empty() {
        status.clone()
    } else {
        command
    };
    let weak_row = weak.clone();
    let weak_details = weak.clone();
    let toggle = move |_event: &gpui::ClickEvent, _window: &mut Window, cx: &mut App| {
        let _ = weak_row.update(cx, |pane, cx| pane.toggle_block_details(id, cx));
    };
    div()
        .id(SharedString::from(format!(
            "terminal.block.row.{}",
            id.get()
        )))
        .flex()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .h(row_height)
        .overflow_hidden()
        .cursor_pointer()
        .when(selected, |row| {
            row.bg(theme::swatch_over(
                shell_palette::ACCENT_TINT,
                shell_palette::CHROME,
            ))
        })
        .when(details_open, |row| {
            row.border_l_2()
                .border_color(theme::swatch(shell_palette::ACCENT))
        })
        .debug_selector(move || format!("terminal.block.{}", id.get()))
        .on_click(toggle)
        .child(components::chip(status, tone, metrics))
        // Running is marked by shape as well as words: colour and the label alone
        // would disappear for a reader who cannot use either cue (R2).
        .when(matches!(row.status, BlockStatus::Running), |row| {
            row.child(components::loading_indicator(metrics))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(monospace_family())
                .text_size(metrics.caption_size())
                .child(SharedString::from(command)),
        )
        .child(
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                .child(SharedString::from(duration)),
        )
        .child(
            components::compact_button(
                strings.terminal_block_details,
                components::Variant::Ghost,
                metrics,
            )
            .id(SharedString::from(format!(
                "terminal.block.details.{}",
                id.get()
            )))
            .debug_selector(move || format!("terminal.block.details.{}", id.get()))
            .on_click(move |_event, _window, cx| {
                // The row under the button is the same toggle; a click must not
                // reach it, or the details would open and close in one press.
                cx.stop_propagation();
                let _ = weak_details.update(cx, |pane, cx| pane.toggle_block_details(id, cx));
            }),
        )
}

/// A detail action that can use the width of a narrow pane honestly.
///
/// Compact controls are normally fixed-height and never shrink. Detail labels such
/// as "Copy command and retained output" are wider than a 180px pane, so these
/// buttons may instead wrap their whole label onto another line; clipping the label
/// or pushing it past the panel would make the action unreadable (R4).
fn detail_action_button(button: gpui::Div, label: &str, metrics: Metrics) -> gpui::Div {
    // A compact button's text leaf has no flex item of its own that can shrink inside
    // the button row, so the caller builds the frame with an empty leaf and this
    // wrapper supplies the real label as a shrinkable flex item. The zero gap keeps
    // that empty leaf from offsetting the label.
    button
        .flex_initial()
        .min_w(metrics.scale(DETAIL_ACTION_MIN_WIDTH))
        .max_w_full()
        .h_auto()
        .min_h(metrics.compact_control_height())
        .whitespace_normal()
        .gap(px(0.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_center()
                .child(SharedString::from(label.to_owned())),
        )
}

fn block_status_label(status: BlockStatus, strings: &crate::app::copy::Strings) -> String {
    match status {
        BlockStatus::Running => strings.terminal_block_running.to_owned(),
        BlockStatus::Unknown => strings.terminal_block_unknown.to_owned(),
        BlockStatus::Exited(code) => format!("{} {code}", strings.terminal_block_exit),
    }
}

fn block_tone(status: BlockStatus) -> Tone {
    match status {
        BlockStatus::Exited(0) => Tone::Positive,
        BlockStatus::Exited(_) => Tone::Danger,
        BlockStatus::Unknown => Tone::Warning,
        BlockStatus::Running => Tone::Neutral,
    }
}

fn duration_label(duration: Option<std::time::Duration>) -> String {
    let Some(duration) = duration else {
        return "\u{2014}".to_owned();
    };
    // Each step keeps two units at most, so a long build reads "12 min 5 s" rather
    // than "725.3 s", and a command too quick to time does not claim it took nothing.
    let millis = duration.as_millis();
    let seconds = duration.as_secs();
    if millis == 0 {
        "<1 ms".to_owned()
    } else if millis < 1000 {
        format!("{millis} ms")
    } else if seconds < 60 {
        format!("{:.1} s", millis as f64 / 1000.0)
    } else if seconds < 3600 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{} h {} min", seconds / 3600, (seconds % 3600) / 60)
    }
}

#[cfg(test)]
mod duration_label_tests {
    use super::duration_label;
    use std::time::Duration;

    #[test]
    fn a_duration_reads_in_the_two_largest_units_it_needs() {
        assert_eq!(duration_label(None), "\u{2014}");
        assert_eq!(duration_label(Some(Duration::from_micros(300))), "<1 ms");
        assert_eq!(duration_label(Some(Duration::from_millis(42))), "42 ms");
        assert_eq!(duration_label(Some(Duration::from_millis(1_250))), "1.2 s");
        assert_eq!(duration_label(Some(Duration::from_secs(725))), "12 min 5 s");
        assert_eq!(
            duration_label(Some(Duration::from_secs(3_725))),
            "1 h 2 min"
        );
    }
}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        // The terminal has no editable text buffer: committed text goes straight to
        // the shell, and the shell decides where it appears.
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.core.has_selection() {
            // A clipboard selection is not an editable selection; reporting it would
            // let an input method replace text the shell already printed.
            return Some(UTF16Selection {
                range: 0..0,
                reversed: false,
            });
        }
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|marked| 0..marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A commit replaces any composition with its final text, so the pending
        // marker is dropped before the text is sent.
        self.marked = None;
        // A floating owner spends even committed text on itself: an input method
        // does not know a menu or the blocks panel holds the keyboard, so this
        // path needs the same guard the key path has, or a commit would land in a
        // shell the user cannot see (ADR-5).
        if self.overlay_owns_keyboard() {
            cx.notify();
            return;
        }
        if self.search_captures_keyboard() {
            self.append_search_query(text, cx);
            return;
        }
        // A commit is program input, including one command that ends in a newline.
        // Multi-line and high-risk confirmation belongs to clipboard paste.
        //
        // It is also what a person typed, which is why it goes through the user send
        // path and not straight into the source: on a serial line the chosen ending is
        // written for a break the commit carries, and the local echo draws the text
        // (R21). Without this a device that does not echo would leave a typist blind,
        // because every printable character and every space arrives here - the key path
        // only sees the characters that are not plain text.
        let bytes = encode_text(text);
        self.write_input(&bytes, cx);
        // The other members of a broadcast group get the commit as text, so each
        // encodes it as its own program expects (R1).
        self.offer_broadcast(BroadcastInput::Text(text.to_owned()), cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !new_text.is_empty()
            && !self.search_captures_keyboard()
            && !self.overlay_owns_keyboard()
            && self.state.accepts_input()
        {
            self.reveal_input(cx);
        }
        self.wake_cursor(cx);
        // Composition is shown next to the caret but nothing is sent until the
        // input method commits, which is what makes Chinese input usable.
        self.marked = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_owned())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cell = self.cell.sanitized();
        let cursor = self.core.visible_cursor()?;
        Some(Bounds::new(
            gpui::point(
                element_bounds.origin.x + px(cursor.column as f32 * cell.width),
                element_bounds.origin.y + px(cursor.row as f32 * cell.height),
            ),
            gpui::size(px(cell.width), px(cell.height)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod overlay_layout_tests {
    use super::*;

    fn input(width: f32, height: f32) -> OverlayLayoutInput {
        OverlayLayoutInput {
            width,
            height,
            panel_visible: false,
            panel_height: 180.0,
            panel_side: OverlayPanelSide::Bottom,
            current_match_row: None,
            current_match_span: None,
            row_height: 20.0,
            grid_top: 0.0,
            pill_visible: false,
            pill_width: 220.0,
            pill_height: 32.0,
            link_hint_visible: false,
            link_hint_height: 28.0,
            failure_hint_visible: false,
            failure_hint_height: 40.0,
            focus_mode: false,
            focus_exit_height: FOCUS_EXIT_BAR_HEIGHT,
            bottom_exit_height: 32.0,
            inset: 8.0,
            narrow: false,
        }
    }

    fn rectangles(layout: OverlayLayout) -> Vec<(&'static str, OverlayRect)> {
        [
            ("panel", layout.panel),
            ("pill", layout.pill),
            ("link", layout.link_hint),
            ("failure hint", layout.failure_hint),
            ("focus exit", layout.focus_exit),
        ]
        .into_iter()
        .filter_map(|(name, rect)| rect.map(|rect| (name, rect)))
        .collect()
    }

    fn assert_no_overlap(layout: OverlayLayout) {
        let rectangles = rectangles(layout);
        for (index, (left_name, left)) in rectangles.iter().enumerate() {
            for (right_name, right) in rectangles.iter().skip(index + 1) {
                assert!(
                    !left.intersects(*right),
                    "{left_name} {left:?} overlaps {right_name} {right:?}"
                );
            }
        }
    }

    fn match_rect_of(input: &OverlayLayoutInput) -> Option<OverlayRect> {
        input.current_match_row.map(|row| {
            let (x, width) = match input.current_match_span {
                Some((start, end)) => (start.max(0.0), (end - start).max(1.0)),
                None => (0.0, input.width.max(0.0)),
            };
            OverlayRect {
                x,
                y: input.grid_top.max(0.0) + row * input.row_height,
                width,
                height: input.row_height,
            }
        })
    }

    #[test]
    fn the_pill_takes_its_measured_width_and_is_capped_at_the_frame() {
        // A pill that fits is drawn as wide as it measured, at its resting corner.
        let mut fits = input(720.0, 460.0);
        fits.pill_visible = true;
        fits.pill_width = 310.0;
        let pill = overlay_layout(fits).pill.expect("the pill is placed");
        assert_eq!(pill.width, 310.0);
        assert_eq!(pill.right(), 720.0 - fits.inset);

        // A pill wider than the frame is capped at the frame less its insets, and
        // stays entirely inside: it gives up pieces of itself, never its edges (R1).
        for width in [120.0, 200.0, 300.0] {
            let mut wide = input(width, 300.0);
            wide.pill_visible = true;
            wide.pill_width = 480.0;
            for panel_visible in [false, true] {
                wide.panel_visible = panel_visible;
                let pill = overlay_layout(wide).pill.expect("the pill is placed");
                assert_eq!(pill.width, width - wide.inset * 2.0, "{width}");
                assert!(pill.x >= wide.inset - 0.5 && pill.right() <= width - wide.inset + 0.5);
                assert!(pill.y >= 0.0 && pill.bottom() <= 300.0);
            }
        }
    }

    #[test]
    fn the_pill_gives_way_one_piece_at_a_time() {
        let pill = ScrollPill {
            words: "New output \u{00b7} Jump to bottom",
            short: "Jump to bottom",
            lines: " (40)".to_owned(),
            shortcut: Some("Ctrl+Shift+End".to_owned()),
            unseen: true,
            widths: [320.0, 240.0, 150.0],
        };
        assert_eq!(pill.natural_width(), 320.0);
        assert_eq!(pill.step(400.0), PillStep::Full);
        assert_eq!(pill.step(320.0), PillStep::Full);
        assert_eq!(pill.step(300.0), PillStep::NoShortcut);
        assert_eq!(pill.step(200.0), PillStep::Short);
        assert_eq!(pill.step(149.0), PillStep::Cut);
    }

    #[test]
    fn every_overlay_combination_avoids_rectangles_and_keeps_the_match_visible() {
        let rows = [None, Some(0.0), Some(10.0), Some(19.0)];
        for narrow in [false, true] {
            for row in rows {
                for mapped in [false, true] {
                    for bits in 0..64 {
                        let mut input = input(if narrow { 300.0 } else { 720.0 }, 460.0);
                        input.narrow = narrow;
                        input.panel_visible = bits & 1 != 0;
                        input.pill_visible = bits & 2 != 0;
                        input.link_hint_visible = bits & 4 != 0;
                        input.focus_mode = bits & 8 != 0;
                        input.panel_side = if bits & 16 != 0 {
                            OverlayPanelSide::Top
                        } else {
                            OverlayPanelSide::Bottom
                        };
                        input.failure_hint_visible = bits & 32 != 0;
                        // The hint's strip comes out of the frame, not the grid the
                        // overlays float over: the frame is taller by the strip, so
                        // every combination is checked over the same 460 of grid.
                        if input.failure_hint_visible {
                            input.height += failure_hint_strip(
                                f32::MAX,
                                input.failure_hint_height,
                                input.inset,
                                input.focus_mode,
                                input.bottom_exit_height,
                            )
                            .unwrap_or_default();
                        }
                        input.current_match_row = row;
                        input.current_match_span = if mapped && row.is_some() {
                            Some((input.width * 0.6, input.width * 0.78))
                        } else {
                            None
                        };
                        let layout = overlay_layout(input);
                        assert_no_overlap(layout);
                        assert_eq!(
                            layout.failure_hint.is_some(),
                            input.failure_hint_visible,
                            "a regular pane always has room for the failure hint (bits={bits})"
                        );
                        if let Some(hint) = layout.failure_hint {
                            for (name, rect) in [
                                ("panel", layout.panel),
                                ("pill", layout.pill),
                                ("link", layout.link_hint),
                            ] {
                                if let Some(rect) = rect {
                                    assert!(
                                        rect.bottom() <= hint.y - input.inset + 0.5,
                                        "{name} {rect:?} reaches the hint's strip {hint:?}"
                                    );
                                }
                            }
                        }

                        if let (Some(panel), Some(match_row)) =
                            (layout.panel, match_rect_of(&input))
                        {
                            assert!(
                                !panel.intersects(match_row),
                                "panel {panel:?} covers match row {match_row:?}"
                            );
                        }
                        if let (Some(pill), Some(match_row)) = (layout.pill, match_rect_of(&input))
                        {
                            assert!(
                                !pill.intersects(match_row),
                                "pill {pill:?} covers the current match {match_row:?} \
                                 (narrow={narrow} row={row:?} mapped={mapped} bits={bits})"
                            );
                        }
                        if input.focus_mode
                            && input.panel_visible
                            && layout.panel_side == OverlayPanelSide::Bottom
                            && let Some(pill) = layout.pill
                        {
                            assert!(
                                pill.y >= input.focus_exit_height + input.inset,
                                "a top pill starts below the focus exit strip: {pill:?}"
                            );
                        }
                        if input.panel_visible
                            && layout.panel_side == OverlayPanelSide::Bottom
                            && let (Some(panel), Some(link)) = (layout.panel, layout.link_hint)
                        {
                            assert!(
                                link.bottom() <= panel.y + 0.5,
                                "link {link:?} rises above bottom panel {panel:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_panel_changes_edges_only_to_uncover_the_current_match() {
        let mut input = input(720.0, 460.0);
        input.panel_visible = true;

        input.current_match_row = Some(19.0);
        input.panel_side = OverlayPanelSide::Bottom;
        let layout = overlay_layout(input);
        assert_eq!(layout.panel_side, OverlayPanelSide::Top);

        input.current_match_row = Some(1.0);
        input.panel_side = OverlayPanelSide::Top;
        let layout = overlay_layout(input);
        assert_eq!(layout.panel_side, OverlayPanelSide::Bottom);

        input.current_match_row = Some(10.0);
        for side in [OverlayPanelSide::Bottom, OverlayPanelSide::Top] {
            input.panel_side = side;
            assert_eq!(
                overlay_layout(input).panel_side,
                side,
                "a middle row gives no reason to move"
            );
        }

        input.current_match_row = None;
        input.panel_side = OverlayPanelSide::Bottom;
        assert_eq!(overlay_layout(input).panel_side, OverlayPanelSide::Bottom);
    }

    #[test]
    fn frame_padding_is_part_of_the_match_row_position() {
        let mut input = input(720.0, 460.0);
        input.panel_visible = true;
        input.panel_side = OverlayPanelSide::Bottom;
        input.current_match_row = Some(13.0);
        input.grid_top = 8.0;
        assert_eq!(
            overlay_layout(input).panel_side,
            OverlayPanelSide::Top,
            "the row reaches eight pixels into the bottom panel once the frame padding is counted"
        );
    }

    #[test]
    fn the_failure_hint_takes_a_strip_under_everything_else() {
        for focus_mode in [false, true] {
            let mut input = input(720.0, 460.0);
            input.panel_visible = true;
            input.pill_visible = true;
            input.link_hint_visible = true;
            input.failure_hint_visible = true;
            input.focus_mode = focus_mode;
            let strip = failure_hint_strip(
                460.0,
                input.failure_hint_height,
                input.inset,
                focus_mode,
                input.bottom_exit_height,
            )
            .expect("a regular pane grants the strip");
            let layout = overlay_layout(input);
            assert_no_overlap(layout);
            let hint = layout.failure_hint.expect("the hint is placed");
            let panel = layout.panel.expect("the panel is placed");
            let link = layout.link_hint.expect("the link hint is placed");
            // The grid ends where the strip begins, and the hint stands below that
            // with a gap: no row of the terminal is under it.
            let grid_bottom = 460.0 - strip;
            assert_eq!(hint.y, grid_bottom + input.inset, "{hint:?}");
            assert_eq!(hint.height, input.failure_hint_height);
            assert!(
                panel.bottom() <= grid_bottom + 0.5,
                "{panel:?} above the strip"
            );
            assert!(
                link.bottom() <= grid_bottom + 0.5,
                "{link:?} above the strip"
            );
            assert!(hint.x >= input.inset - 0.5 && hint.right() <= 720.0 - input.inset + 0.5);
            if focus_mode {
                assert_eq!(
                    hint.bottom(),
                    460.0 - input.bottom_exit_height - input.inset,
                    "the hint clears the focus exit control: {hint:?}"
                );
                assert_eq!(layout.panel_bottom_inset, 460.0 - panel.bottom());
            } else {
                assert_eq!(hint.bottom(), 460.0 - input.inset);
                assert_eq!(layout.panel_bottom_inset, strip);
            }
        }

        // Without the panel the hint stands on the frame's bottom inset.
        let mut alone = input(300.0, 200.0);
        alone.narrow = true;
        alone.failure_hint_visible = true;
        let hint = overlay_layout(alone)
            .failure_hint
            .expect("the hint is placed");
        assert_eq!(hint.bottom(), 200.0 - alone.inset);
        assert_eq!(hint.width, 300.0 - alone.inset * 2.0);

        // A pane that would give more than half of itself keeps its rows instead.
        let mut short = input(300.0, 120.0);
        short.panel_visible = true;
        short.focus_mode = true;
        short.failure_hint_visible = true;
        assert!(failure_hint_strip(120.0, 40.0, 8.0, true, 32.0).is_none());
        let layout = overlay_layout(short);
        assert_no_overlap(layout);
        assert!(layout.failure_hint.is_none(), "{layout:?}");
        let mut without = short;
        without.failure_hint_visible = false;
        assert_eq!(
            format!("{layout:?}"),
            format!("{:?}", overlay_layout(without)),
            "an omitted hint changes nothing else"
        );
    }

    #[test]
    fn a_short_pane_omits_the_optional_link_hint_before_overlapping() {
        let mut input = input(300.0, 170.0);
        input.panel_visible = true;
        input.pill_visible = true;
        input.link_hint_visible = true;
        input.focus_mode = true;
        input.narrow = true;
        let layout = overlay_layout(input);
        assert_no_overlap(layout);
        assert!(
            layout.link_hint.is_none(),
            "there is no free lane for the optional hint: {layout:?}"
        );
    }

    #[test]
    fn a_right_side_row_zero_match_slides_the_pill_left_inside_its_lane() {
        let mut input = input(720.0, 460.0);
        input.panel_visible = true;
        input.pill_visible = true;
        input.panel_side = OverlayPanelSide::Bottom;
        // A history hit revealed at viewport row 0, in the right portion of a long
        // line: the resting top-right pill would cover it.
        input.current_match_row = Some(0.0);
        input.current_match_span = Some((520.0, 600.0));
        let layout = overlay_layout(input);
        let pill = layout.pill.expect("a 720x460 frame has room for the pill");
        let match_row = match_rect_of(&input).unwrap();
        assert!(
            !pill.intersects(match_row),
            "the pill never covers the current match: {pill:?} vs {match_row:?}"
        );
        assert!(
            pill.right() <= match_row.x + 0.5,
            "with room on the left the pill slides left rather than moving vertically: {pill:?}"
        );
        assert_eq!(
            pill.y, 0.0,
            "a horizontal move keeps the pill's row inside its lane: {pill:?}"
        );
        assert!(
            layout.pill_right_inset > input.inset,
            "the right inset carries the slide to the render path: {}",
            layout.pill_right_inset
        );
    }

    #[test]
    fn a_wide_match_moves_the_pill_vertically_when_the_lane_is_too_narrow_to_slide() {
        let mut input = input(720.0, 460.0);
        input.panel_visible = true;
        input.pill_visible = true;
        input.panel_side = OverlayPanelSide::Bottom;
        // The span is too wide for the pill to fit left of it: x would be negative.
        input.current_match_row = Some(0.0);
        input.current_match_span = Some((100.0, 700.0));
        let layout = overlay_layout(input);
        let pill = layout
            .pill
            .expect("a tall frame still fits the pill vertically");
        let match_row = match_rect_of(&input).unwrap();
        assert!(
            !pill.intersects(match_row),
            "the pill never covers the current match: {pill:?} vs {match_row:?}"
        );
        assert!(
            pill.y >= match_row.bottom() - 0.5,
            "the pill steps below the match it cannot slide around: {pill:?} vs {match_row:?}"
        );
    }

    #[test]
    fn a_bottom_lane_pill_steps_above_a_match_near_the_bottom() {
        let mut input = input(720.0, 460.0);
        // No visible panel: the pill rests in the bottom lane.
        input.pill_visible = true;
        input.current_match_row = Some(21.0);
        input.current_match_span = Some((200.0, 700.0));
        let layout = overlay_layout(input);
        let pill = layout.pill.expect("the pill fits above the match");
        let match_row = match_rect_of(&input).unwrap();
        assert!(
            !pill.intersects(match_row),
            "the pill never covers the current match: {pill:?} vs {match_row:?}"
        );
    }

    #[test]
    fn a_genuinely_too_small_frame_omits_the_pill_rather_than_covering_the_match() {
        let mut input = input(300.0, 120.0);
        input.panel_visible = true;
        input.pill_visible = true;
        input.panel_side = OverlayPanelSide::Bottom;
        input.narrow = true;
        // A full-width row-0 match in a frame where the panel leaves no vertical room.
        input.current_match_row = Some(0.0);
        input.current_match_span = None;
        let layout = overlay_layout(input);
        assert!(
            layout.pill.is_none(),
            "no legal position exists, so the pill is omitted rather than overlapped: {layout:?}"
        );
    }

    #[test]
    fn the_pill_stays_put_when_the_match_is_not_underneath_it() {
        let mut input = input(720.0, 460.0);
        input.panel_visible = true;
        input.pill_visible = true;
        input.panel_side = OverlayPanelSide::Bottom;
        // A left-portion match at row 0 does not reach the resting top-right pill.
        input.current_match_row = Some(0.0);
        input.current_match_span = Some((20.0, 120.0));
        let layout = overlay_layout(input);
        let pill = layout.pill.expect("the pill is drawn");
        assert_eq!(
            pill.x,
            (input.width - input.inset - 220.0).max(input.inset),
            "the resting position is kept exactly: {pill:?}"
        );
        assert_eq!(
            layout.pill_right_inset, input.inset,
            "the resting right inset is the standard one"
        );
    }
}

#[cfg(test)]
mod output_repaint_tests {
    use super::*;

    #[gpui::test]
    fn small_replies_repaint_immediately_and_a_burst_flushes_after_its_last_read(
        cx: &mut gpui::TestAppContext,
    ) {
        let pane = cx.new(|cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        let paints = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = paints.clone();
        let _observe = cx.update(|app| app.observe(&pane, move |_, _| count.set(count.get() + 1)));
        for bytes in [1, 2, 65_536, 1, 65_536] {
            pane.update(cx, |pane, cx| pane.repaint_ssh_output(bytes, cx));
        }
        cx.run_until_parked();
        assert_eq!(paints.get(), 2);
        cx.executor().advance_clock(Duration::from_millis(32));
        cx.run_until_parked();
        assert_eq!(paints.get(), 3);
        cx.executor().advance_clock(Duration::from_millis(100));
        pane.update(cx, |pane, cx| pane.repaint_ssh_output(1, cx));
        cx.run_until_parked();
        assert_eq!(paints.get(), 4);
    }
}

#[cfg(test)]
mod ink_tests {
    use super::{apca, ink};

    fn contrast(text: gpui::Rgba, background: gpui::Rgba) -> f32 {
        apca(text, background).abs()
    }

    fn rgb(hex: u32) -> gpui::Rgba {
        gpui::rgb(hex)
    }

    #[test]
    fn a_pale_colour_on_a_light_canvas_is_made_legible() {
        // A grey chosen for a dark terminal, on the light one.
        let drawn = ink(rgb(0xe6e6e6), rgb(0xfcfcfd), false);
        assert!(contrast(drawn, rgb(0xfcfcfd)) >= 44.9);
    }

    #[test]
    fn a_dark_colour_on_a_dark_canvas_is_made_legible() {
        let drawn = ink(rgb(0x1a1c22), rgb(0x0b0c10), false);
        assert!(contrast(drawn, rgb(0x0b0c10)) >= 44.9);
    }

    #[test]
    fn white_text_on_a_black_cell_stays_readable_in_the_light_terminal() {
        // The pair a status line or a prompt segment paints: the light terminal keeps
        // black dark and white light, so the pair reads without any correction.
        let black = rgb(crate::app::theme::terminal_light_for_test(0x353941));
        let white = rgb(crate::app::theme::terminal_light_for_test(0xbabec4));
        assert!(contrast(white, black) >= 60.0);
        assert_eq!(ink(white, black, false), white);
    }

    #[test]
    fn apca_matches_the_reference_values() {
        // Reference pairs from the APCA documentation.
        assert!((apca(rgb(0x888888), rgb(0xffffff)) - 63.1).abs() < 0.2);
        assert!((apca(rgb(0xffffff), rgb(0x888888)) + 68.5).abs() < 0.2);
        assert!((apca(rgb(0x000000), rgb(0xaaaaaa)) - 58.1).abs() < 0.2);
    }

    #[test]
    fn readable_colours_are_left_as_they_are() {
        assert_eq!(ink(rgb(0x1f2329), rgb(0xfcfcfd), false), rgb(0x1f2329));
        assert_eq!(ink(rgb(0xe6e9f0), rgb(0x0b0c10), false), rgb(0xe6e9f0));
    }

    #[test]
    fn dim_text_is_dimmer_yet_still_readable() {
        let canvas = rgb(0x0b0c10);
        let regular = ink(rgb(0xe6e9f0), canvas, false);
        let dim = ink(rgb(0xe6e9f0), canvas, true);
        assert!(contrast(dim, canvas) < contrast(regular, canvas));
        assert!(contrast(dim, canvas) >= 29.9);
    }

    #[test]
    fn an_ended_session_dims_its_text_but_keeps_selection_and_search_hits() {
        use super::cell_dimmed;
        // A live pane draws what the program asked for.
        assert!(!cell_dimmed(false, false, false, None));
        assert!(cell_dimmed(true, false, false, None));
        // An ended pane dims every plain cell, and leaves the ones being acted on.
        assert!(cell_dimmed(false, true, false, None));
        assert!(
            !cell_dimmed(false, true, true, None),
            "a selection keeps its ink"
        );
        assert!(
            !cell_dimmed(false, true, false, Some(false)),
            "a search hit keeps its ink"
        );
        assert!(
            !cell_dimmed(false, true, false, Some(true)),
            "the current hit keeps its ink"
        );
        // The dimmed ink is quieter than the live one on either kind of terminal, and
        // never below the floor dim text may sink to.
        for (text, canvas) in [
            (0xe6e9f0, 0x0b0c10),
            (0x1f2329, 0xfcfcfd),
            (0x6b7280, 0x0b0c10),
        ] {
            let live = ink(
                rgb(text),
                rgb(canvas),
                cell_dimmed(false, false, false, None),
            );
            let ended = ink(
                rgb(text),
                rgb(canvas),
                cell_dimmed(false, true, false, None),
            );
            assert_ne!(
                live, ended,
                "{text:06x} on {canvas:06x} reads quieter once ended"
            );
            assert!(contrast(ended, rgb(canvas)) <= contrast(live, rgb(canvas)));
            assert!(
                contrast(ended, rgb(canvas)) >= super::DIM_CONTRAST_FLOOR - 0.1,
                "{text:06x} on {canvas:06x} stays readable once ended"
            );
        }
    }

    #[test]
    fn paths_are_quoted_only_when_the_shell_would_act_on_them() {
        use super::quote_posix_path;
        assert_eq!(quote_posix_path("/home/me/a.txt"), "/home/me/a.txt");
        assert_eq!(
            quote_posix_path("/home/me/my file.txt"),
            "'/home/me/my file.txt'"
        );
        assert_eq!(quote_posix_path("it's"), "'it'\\''s'");
        assert_eq!(quote_posix_path("~/下载/x"), "'~/下载/x'");
    }

    #[test]
    fn a_dropped_path_is_quoted_the_way_its_shell_reads_it() {
        use super::{ShellQuoting, quote_path_for_shell};
        let posix = ShellQuoting::Posix;
        assert_eq!(quote_path_for_shell("/tmp/a.png", posix), "/tmp/a.png");
        assert_eq!(
            quote_path_for_shell("/tmp/my file.png", posix),
            "'/tmp/my file.png'"
        );
        assert_eq!(
            quote_path_for_shell("/tmp/it's.png", posix),
            "'/tmp/it'\\''s.png'"
        );
        let pwsh = ShellQuoting::PowerShell;
        assert_eq!(
            quote_path_for_shell("C:\\Users\\me\\a.png", pwsh),
            "C:\\Users\\me\\a.png"
        );
        assert_eq!(
            quote_path_for_shell("C:\\Users\\me\\my file.png", pwsh),
            "'C:\\Users\\me\\my file.png'"
        );
        assert_eq!(
            quote_path_for_shell("C:\\it's $x.png", pwsh),
            "'C:\\it''s $x.png'"
        );
        let cmd = ShellQuoting::Cmd;
        assert_eq!(
            quote_path_for_shell("C:\\Users\\me\\a.png", cmd),
            "C:\\Users\\me\\a.png"
        );
        assert_eq!(
            quote_path_for_shell("C:\\Program Files\\a&b.png", cmd),
            "\"C:\\Program Files\\a&b.png\""
        );
        assert_eq!(
            quote_path_for_shell("C:\\%PATH%\\a b.png", cmd),
            "\"C:\\\\\"^%\"PATH\"^%\"\\a b.png\"",
            "a percent sign is typed escaped, outside the quotes"
        );
        assert_eq!(
            quote_path_for_shell("C:\\My Dir\\", cmd),
            "\"C:\\My Dir\\\\\"",
            "a trailing backslash does not escape the closing quote"
        );
        let wsl = ShellQuoting::Wsl;
        assert_eq!(
            quote_path_for_shell("C:\\Users\\me\\a.png", wsl),
            "/mnt/c/Users/me/a.png"
        );
        assert_eq!(
            quote_path_for_shell("D:\\My Files\\it's.png", wsl),
            "'/mnt/d/My Files/it'\\''s.png'"
        );
        assert_eq!(
            quote_path_for_shell("\\\\wsl$\\Ubuntu\\home\\me\\a.txt", wsl),
            "/home/me/a.txt"
        );
        assert_eq!(
            quote_path_for_shell("\\\\wsl.localhost\\Ubuntu\\home\\me", wsl),
            "/home/me"
        );
        assert_eq!(super::wsl_path("C:\\"), "/mnt/c");
        assert_eq!(
            super::wsl_path("\\\\server\\share\\a"),
            "\\\\server\\share\\a",
            "a share WSL does not mount is kept as it is"
        );
    }

    #[test]
    fn the_quoting_follows_the_shell_program() {
        use super::ShellQuoting;
        use shellune_core::LocalShellKind;
        let builtin = |program: &str| shellune_core::LocalShell::new("x", program);
        assert_eq!(
            ShellQuoting::for_shell(&builtin("/bin/zsh"), false),
            ShellQuoting::Posix
        );
        assert_eq!(
            ShellQuoting::for_shell(&builtin("pwsh"), false),
            ShellQuoting::Posix,
            "outside Windows every shell takes POSIX quotes"
        );
        assert_eq!(
            ShellQuoting::for_shell(
                &builtin("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
                true
            ),
            ShellQuoting::PowerShell
        );
        assert_eq!(
            ShellQuoting::for_shell(&builtin("pwsh.exe"), true),
            ShellQuoting::PowerShell
        );
        assert_eq!(
            ShellQuoting::for_shell(&builtin("C:\\Windows\\System32\\cmd.exe"), true),
            ShellQuoting::Cmd
        );
        assert_eq!(
            ShellQuoting::for_shell(&builtin("C:\\tools\\nu.exe"), true),
            ShellQuoting::Cmd
        );
        let git_bash =
            builtin("C:\\Program Files\\Git\\bin\\bash.exe").with_kind(LocalShellKind::GitBash);
        assert_eq!(
            ShellQuoting::for_shell(&git_bash, true),
            ShellQuoting::Posix
        );
        let wsl = builtin("wsl.exe").with_kind(LocalShellKind::Wsl {
            distro: "Ubuntu".to_owned(),
        });
        assert_eq!(ShellQuoting::for_shell(&wsl, true), ShellQuoting::Wsl);
        assert_eq!(ShellQuoting::for_shell(&wsl, false), ShellQuoting::Posix);
    }

    #[test]
    fn text_hidden_on_purpose_stays_hidden() {
        assert_eq!(ink(rgb(0x334455), rgb(0x334455), false), rgb(0x334455));
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    #[gpui::test]
    async fn the_pointer_keeps_one_shape_over_a_redrawing_program_and_overlays_set_theirs_only_when_hovered(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        // History above the screen, so the scrollbar track is drawn over the grid.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                for line in 0..80 {
                    pane.feed_for_test(format!("line {line}\r\n").as_bytes(), cx);
                }
            });
        });
        cx.run_until_parked();
        let viewport = cx
            .debug_bounds("terminal.viewport")
            .expect("the grid is drawn");
        let thumb = cx
            .debug_bounds("terminal.scrollbar.thumb")
            .expect("history draws the scrollbar");
        cx.simulate_mouse_move(viewport.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        let cursor = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.cursor_style_for_test())
        };
        assert_eq!(cursor(cx), gpui::CursorStyle::IBeam);
        // A program redrawing under a still pointer, spinner title and all, leaves the
        // pointer as it is: no frame falls back to the arrow (R4).
        for frame in ["⠋", "⠙", "⠹", "⠸"].iter().cycle().take(12) {
            cx.update(|_, app| {
                pane.update(app, |pane, cx| {
                    pane.feed_for_test(
                        format!("\x1b]0;{frame} omp\x07\r{frame} working").as_bytes(),
                        cx,
                    );
                });
            });
            cx.run_until_parked();
            assert_eq!(cursor(cx), gpui::CursorStyle::IBeam, "frame {frame}");
        }
        // The scrollbar asks for its own pointer only under the mouse.
        cx.simulate_mouse_move(thumb.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_ne!(cursor(cx), gpui::CursorStyle::IBeam);
        cx.simulate_mouse_move(viewport.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(cursor(cx), gpui::CursorStyle::IBeam);
    }

    #[gpui::test]
    async fn blank_history_completion_leaves_right_and_escape_to_the_shell(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Light,
                Locale::Chinese,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.focus(pane.read(app).focus_handle());
            pane.update(app, |pane, cx| {
                pane.feed_for_test(b"\x1b]133;B\x07\x1b]633;E;ls \x07\x1b]133;C\x07\x1b]133;D;0\x07\r\n$ \x1b]133;B\x07ls", cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal.history-completion").is_none());
        cx.simulate_keystrokes("right escape");
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            b"\x1b[C\x1b"
        );
    }

    #[gpui::test]
    async fn history_completion_accepts_edits_and_preserves_tab(cx: &mut gpui::TestAppContext) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.focus(pane.read(app).focus_handle());
            pane.update(app, |pane, cx| {
                pane.feed_for_test(b"\x1b]133;B\x07echo hello\x1b]133;C\x07\r\nhello\r\n\x1b]133;D;0\x07$ \x1b]133;B\x07ec", cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal.history-completion").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal.history-completion").is_none());
        cx.update(|_, app| pane.update(app, |pane, cx| pane.feed_for_test(b"h", cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        cx.simulate_input("!");
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            b"o hello!"
        );
        cx.simulate_keystrokes("tab enter");
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            b"o hello!\t\r"
        );
    }
}

#[cfg(test)]
mod protocol_response_tests {
    use super::*;

    fn pane_with_appearance(
        appearance: theme::Appearance,
        cx: &mut gpui::Context<TerminalPane>,
    ) -> TerminalPane {
        TerminalPane::without_process(
            LocalShell::new("Test shell", "test-shell"),
            EventTag::new(shellune_core::SessionId::new(), 0),
            GridSize::new(80, 24),
            shellune_terminal::DEFAULT_FONT_SIZE,
            appearance,
            Locale::English,
            cx,
        )
    }

    #[gpui::test]
    fn colour_queries_reach_the_session_in_the_panes_own_light_palette(
        cx: &mut gpui::TestAppContext,
    ) {
        let pane = cx.new(|cx| pane_with_appearance(theme::Appearance::Light, cx));
        pane.update(cx, |pane, cx| {
            pane.feed_for_test(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07", cx)
        });
        let sent = cx.update(|app| pane.read(app).sent().to_vec());
        assert_eq!(
            String::from_utf8_lossy(&sent),
            "\x1b]10;rgb:2727/2b2b/3434\x07\
             \x1b]11;rgb:fdfd/fdfd/fefe\x07\
             \x1b]12;rgb:1e1e/5a5a/d9d9\x07"
                .replace(' ', "")
        );
    }

    #[gpui::test]
    fn concurrent_panes_answer_for_their_own_snapshots(cx: &mut gpui::TestAppContext) {
        let dark = cx.new(|cx| pane_with_appearance(theme::Appearance::Dark, cx));
        let light = cx.new(|cx| pane_with_appearance(theme::Appearance::Light, cx));
        for pane in [&dark, &light] {
            pane.update(cx, |pane, cx| pane.feed_for_test(b"\x1b]11;?\x07", cx));
        }
        let dark_answer = cx.update(|app| dark.read(app).sent().to_vec());
        let light_answer = cx.update(|app| light.read(app).sent().to_vec());
        assert_eq!(
            String::from_utf8_lossy(&dark_answer),
            "\x1b]11;rgb:0e0e/1010/1414\x07"
        );
        assert_eq!(
            String::from_utf8_lossy(&light_answer),
            "\x1b]11;rgb:fdfd/fdfd/fefe\x07"
        );
    }

    #[gpui::test]
    fn a_palette_update_replaces_the_snapshot_used_by_later_answers(cx: &mut gpui::TestAppContext) {
        let pane = cx.new(|cx| pane_with_appearance(theme::Appearance::Dark, cx));
        pane.update(cx, |pane, cx| {
            pane.feed_for_test(b"\x1b]11;?\x07", cx);
            pane.set_terminal_appearance(theme::Appearance::Light);
            pane.feed_for_test(b"\x1b]11;?\x07", cx);
        });
        let sent = cx.update(|app| pane.read(app).sent().to_vec());
        assert_eq!(
            String::from_utf8_lossy(&sent),
            "\x1b]11;rgb:0e0e/1010/1414\x07\x1b]11;rgb:fdfd/fdfd/fefe\x07"
        );
    }

    #[gpui::test]
    fn a_full_input_budget_retries_whole_responses_before_later_input(
        cx: &mut gpui::TestAppContext,
    ) {
        let pane = cx.new(|cx| pane_with_appearance(theme::Appearance::Dark, cx));
        pane.update(cx, |pane, cx| {
            pane.reject_next_writes_for_test(3);
            pane.feed_for_test(b"\x1b]10;?\x07", cx);
            pane.feed_for_test(b"\x1b]11;?\x07", cx);
            assert!(pane.protocol_writes_pending_for_test());
            assert!(
                pane.sent().is_empty(),
                "a refused write is not recorded as sent"
            );

            // This key arrives while the responses are still impossible to queue. It
            // is refused rather than allowed to overtake either older protocol answer.
            pane.type_text("x", cx);
            assert!(pane.protocol_writes_pending_for_test());
            assert!(pane.sent().is_empty());

            // Capacity returns. Both responses are written once, whole and in their
            // original order, and only then can later user input follow them.
            pane.flush_protocol_writes_for_test(cx);
            assert!(!pane.protocol_writes_pending_for_test());
            pane.type_text("y", cx);
            pane.flush_protocol_writes_for_test(cx);
        });
        let sent = cx.update(|app| pane.read(app).sent().to_vec());
        let expected = "\x1b]10;rgb:dddd/e0e0/e5e5\x07\
                        \x1b]11;rgb:0e0e/1010/1414\x07y"
            .replace(' ', "");
        assert_eq!(String::from_utf8_lossy(&sent), expected);
        assert_eq!(
            sent.windows(4).filter(|part| *part == b"\x1b]10").count(),
            1
        );
        assert_eq!(
            sent.windows(4).filter(|part| *part == b"\x1b]11").count(),
            1
        );
    }

    #[gpui::test]
    fn a_refused_protocol_response_retries_without_more_output(cx: &mut gpui::TestAppContext) {
        let pane = cx.new(|cx| pane_with_appearance(theme::Appearance::Dark, cx));
        pane.update(cx, |pane, cx| {
            pane.reject_next_writes_for_test(1);
            pane.feed_for_test(b"\x1b]11;?\x07", cx);
            assert!(pane.protocol_writes_pending_for_test());
        });
        cx.executor().advance_clock(OUTPUT_POLL_INTERVAL);
        cx.run_until_parked();
        let sent = cx.update(|app| pane.read(app).sent().to_vec());
        assert_eq!(
            String::from_utf8_lossy(&sent),
            "\x1b]11;rgb:0e0e/1010/1414\x07"
        );
    }

    #[cfg(test)]
    fn scripted_serial_link() -> SerialLink {
        let port =
            shellune_serial::testing::fake("COM3", shellune_serial::testing::FakeSpec::new());
        SerialLink::holding(shellune_serial::testing::session_over(
            port,
            shellune_serial::SerialConfig::default(),
        ))
    }

    #[gpui::test]
    fn a_serial_reconnect_does_not_receive_the_old_sessions_pending_colour_answer(
        cx: &mut gpui::TestAppContext,
    ) {
        let pane = cx.new(|cx| {
            TerminalPane::start_serial_with(
                scripted_serial_link(),
                "COM3",
                "115200 8N1, none flow control",
                false,
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        pane.update(cx, |pane, cx| {
            pane.reject_next_writes_for_test(1);
            pane.feed_for_test(b"\x1b]10;?\x07", cx);
            assert!(pane.protocol_writes_pending_for_test());

            pane.disconnect_serial(cx);
            assert!(
                !pane.protocol_writes_pending_for_test(),
                "the old link's unanswered query dies with that link"
            );

            pane.reconnect_serial_with("COM3", Ok(scripted_serial_link()), cx);
            pane.flush_protocol_writes_for_test(cx);
            assert!(
                pane.sent().is_empty(),
                "nothing from the old session is queued onto the new link"
            );

            pane.feed_for_test(b"\x1b]11;?\x07", cx);
            pane.flush_protocol_writes_for_test(cx);
        });
        let sent = cx.update(|app| pane.read(app).sent().to_vec());
        assert_eq!(
            String::from_utf8_lossy(&sent),
            "\x1b]11;rgb:0e0e/1010/1414\x07"
        );
        assert!(
            !sent.windows(4).any(|part| part == b"\x1b]10"),
            "the old session's foreground answer never reaches the reconnected link"
        );
    }

    #[gpui::test]
    fn a_serial_reconnect_reports_the_same_program_title_again(cx: &mut gpui::TestAppContext) {
        let pane = cx.new(|cx| {
            TerminalPane::start_serial_with(
                scripted_serial_link(),
                "COM3",
                "115200 8N1, none flow control",
                false,
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        pane.update(cx, |pane, cx| {
            pane.feed_for_test(b"\x1b]0;minicom\x07", cx);
            assert_eq!(pane.take_title_change(), Some(Some("minicom".to_owned())));

            // The session ends: the title goes with it, and the window hears so.
            pane.disconnect_serial(cx);
            assert_eq!(pane.program_title(), None);
            assert_eq!(pane.take_title_change(), Some(None));

            // On the new link the same title is a change again, not a repeat.
            pane.reconnect_serial_with("COM3", Ok(scripted_serial_link()), cx);
            assert_eq!(pane.take_title_change(), None, "nothing left to forget");
            pane.feed_for_test(b"\x1b]0;minicom\x07", cx);
            assert_eq!(pane.take_title_change(), Some(Some("minicom".to_owned())));

            // A reconnect straight from a live link forgets it as well.
            pane.reconnect_serial_with("COM3", Ok(scripted_serial_link()), cx);
            assert_eq!(pane.program_title(), None);
            assert_eq!(pane.take_title_change(), Some(None));
        });
    }

    #[gpui::test]
    fn output_floods_keep_the_protocol_response_order(cx: &mut gpui::TestAppContext) {
        let pane = cx.new(|cx| pane_with_appearance(theme::Appearance::Dark, cx));
        pane.update(cx, |pane, cx| {
            pane.feed_for_test(b"startup output\r\n\x1b]10;?\x07", cx);
            pane.feed_for_test(b"\x1b[c\x1b]11;?\x07", cx);
            pane.feed_for_test(&vec![b'x'; 64 * 1024], cx);
        });
        let bytes = cx.update(|app| pane.read(app).sent().to_vec());
        let sent = String::from_utf8_lossy(&bytes).into_owned();
        let foreground = sent.find("\x1b]10;").expect("foreground answered");
        let attributes = sent.find("\x1b[?").expect("attributes answered");
        let background = sent.find("\x1b]11;").expect("background answered");
        assert!(
            foreground < attributes && attributes < background,
            "answers keep wire order under output flood: {sent:?}"
        );
    }
}

#[cfg(test)]
mod flood_batch_tests {
    use super::*;
    #[test]
    fn adjacent_output_is_coalesced_without_moving_exit_or_status() {
        let events = coalesce_output(vec![
            SourceEvent::Data(vec![1]),
            SourceEvent::Data(vec![2]),
            SourceEvent::Exited(ExitReport::Clean),
            SourceEvent::Data(vec![3]),
        ]);
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0], SourceEvent::Data(bytes) if bytes == &[1, 2]));
        assert!(matches!(&events[1], SourceEvent::Exited(ExitReport::Clean)));
        assert!(matches!(&events[2], SourceEvent::Data(bytes) if bytes == &[3]));
    }
}

#[cfg(test)]
mod selection_drag_tests {
    use super::*;

    #[gpui::test]
    async fn slow_drag_during_streaming_output_keeps_original_anchor_line(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        cx.run_until_parked();

        // Fill the screen with numbered lines so row 5 holds a distinct marker.
        let rows = cx.update(|_, app| pane.read(app).grid.rows);
        assert!(rows >= 8, "test viewport should have at least 8 rows");
        let target_row = 5usize;
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                for index in 0..rows {
                    let line = if index + 1 < rows {
                        format!("line-{index:02}-anchor-test\r\n")
                    } else {
                        format!("line-{index:02}-anchor-test")
                    };
                    pane.feed_for_test(line.as_bytes(), cx);
                }
            });
        });
        cx.run_until_parked();

        let (down_pos, drag_pos) = cx.update(|_, app| {
            let pane = pane.read(app);
            let bounds = pane.viewport.expect("viewport measured");
            let cell = pane.cell.sanitized();
            let y = f32::from(bounds.origin.y) + (target_row as f32 + 0.5) * cell.height;
            let x = f32::from(bounds.origin.x) + 0.25 * cell.width;
            (
                point(px(x), px(y)),
                point(px(x + SELECTION_DRAG_THRESHOLD + cell.width * 6.0), px(y)),
            )
        });

        // Mouse down records the anchor without starting the selection yet.
        cx.simulate_mouse_down(down_pos, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.update(|_, app| pane.read(app).drag.is_some_and(|drag| !drag.started)),
            "a single press waits for the drag threshold before starting selection"
        );

        // Streaming output arrives before the pointer crosses the threshold,
        // scrolling the target line up by 4 rows.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                for index in 0..4 {
                    pane.feed_for_test(format!("\r\nstream-{index:02}-extra").as_bytes(), cx);
                }
            });
        });
        cx.run_until_parked();

        // Move past the threshold and release.
        cx.simulate_mouse_move(
            drag_pos,
            Some(MouseButton::Left),
            gpui::Modifiers::default(),
        );
        cx.simulate_mouse_up(drag_pos, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();

        let selected = cx.update(|_, app| pane.read(app).core.selection_text());
        let selected = selected.expect("selection should be established after drag");
        assert!(
            selected.starts_with(&format!("line-{target_row:02}")),
            "selection start must stay anchored to line-{target_row:02} despite streaming scroll, got: {selected:?}"
        );
    }
}

/// Reading the history and selecting a block, where the terminal used to panic.
#[cfg(test)]
mod history_view_and_block_tests {
    use super::*;

    fn test_pane(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<TerminalPane>, &mut gpui::VisualTestContext) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        cx.run_until_parked();
        (pane, cx)
    }

    fn feed(pane: &gpui::Entity<TerminalPane>, cx: &mut gpui::VisualTestContext, output: &str) {
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_live_for_test(output.as_bytes(), cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            let _ = window.draw(app);
        });
    }

    #[gpui::test]
    async fn output_below_fixed_lines_keeps_the_history_being_read(cx: &mut gpui::TestAppContext) {
        // Little history, and one that is full.
        for scrollback in [None, Some(shellune_terminal::MIN_SCROLLBACK)] {
            let (pane, cx) = test_pane(cx);
            let lines = scrollback.map_or(60, |limit| limit + 200);
            if let Some(limit) = scrollback {
                cx.update(|_, app| pane.update(app, |pane, _| pane.core.set_scrollback(limit)));
            }
            let output: String = (0..lines).map(|line| format!("line {line}\r\n")).collect();
            feed(&pane, cx, &output);
            // Opening a side panel changes the number of columns.
            for width in [900.0, 640.0] {
                cx.simulate_resize(gpui::size(px(width), px(480.0)));
                cx.run_until_parked();
                let rows = cx.update(|_, app| pane.read(app).grid.rows);
                for back in [3, i32::MAX / 2] {
                    let view = |cx: &mut gpui::VisualTestContext| {
                        cx.update(|_, app| {
                            let core = &pane.read(app).core;
                            let offset = core.display_offset();
                            (offset, core.snapshot().text()[..offset.min(rows)].to_vec())
                        })
                    };
                    cx.update(|_, app| {
                        pane.update(app, |pane, _| {
                            pane.core.scroll_to_bottom();
                            pane.core.scroll(back);
                        });
                    });
                    let before = view(cx);
                    assert!(before.0 > 0);
                    for output in [
                        format!("\x1b[2;{rows}r\x1b[{rows};1H{}", "x\r\n".repeat(60)),
                        "\x1b[5;1H\x1b[M".to_owned(),
                        format!("\x1b[2;{rows}r\x1b[9S"),
                        "\x1b[5;1H\x1b[2L".to_owned(),
                    ] {
                        for _ in 0..20 {
                            feed(&pane, cx, &output);
                            feed(&pane, cx, "\x1b[r");
                        }
                        assert_eq!(view(cx), before, "{output:?}");
                    }
                }
            }
        }
    }

    #[gpui::test]
    async fn a_block_dragged_inside_the_last_column_copies_nothing(cx: &mut gpui::TestAppContext) {
        let (pane, cx) = test_pane(cx);
        let cols = cx.update(|_, app| pane.read(app).grid.cols);
        let line = "x".repeat(cols - 1) + "y";
        feed(&pane, cx, &format!("{line}\r\n{line}\r\n{line}\r\n"));
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.style_config.copy_on_select = true;
                cx.write_to_clipboard(ClipboardItem::new_string("kept".to_owned()));
            });
        });
        let at = |cx: &mut gpui::VisualTestContext, row: f32, column: f32| {
            cx.update(|_, app| {
                let pane = pane.read(app);
                let bounds = pane.viewport.expect("viewport measured");
                let cell = pane.cell.sanitized();
                bounds.origin + point(px(column * cell.width), px((row + 0.5) * cell.height))
            })
        };
        let last = (cols - 1) as f32;
        let alt = gpui::Modifiers::alt();
        let drag = |cx: &mut gpui::VisualTestContext, from: (f32, f32), to: (f32, f32)| {
            let (from, to) = (at(cx, from.0, from.1), at(cx, to.0, to.1));
            cx.simulate_mouse_down(from, MouseButton::Left, alt);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), alt);
            cx.run_until_parked();
            // The copy key and the menu's copy, before the button is up.
            let held = cx.update(|window, app| {
                pane.update(app, |pane, cx| {
                    assert_eq!(pane.core.selection_kind(), Some(SelectionType::Block));
                    pane.copy_selection(cx);
                    let text = pane.core.selection_text();
                    assert_eq!(pane.copy_selection_from_key(window, cx), text.is_some());
                    text
                })
            });
            // Again for the copy on release.
            cx.simulate_mouse_up(to, MouseButton::Left, alt);
            cx.simulate_mouse_down(from, MouseButton::Left, alt);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), alt);
            cx.simulate_mouse_up(to, MouseButton::Left, alt);
            cx.run_until_parked();
            let copied = cx.update(|_, app| {
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .expect("text on the clipboard")
            });
            (held, copied)
        };

        let (upper, lower) = ((0.0, last + 0.75), (2.0, last + 0.25));
        assert_eq!(drag(cx, upper, lower), (None, "kept".to_owned()));
        assert_eq!(drag(cx, lower, upper), (None, "kept".to_owned()));

        let column = "y\ny\ny".to_owned();
        let (upper, lower) = ((0.0, last + 0.25), (2.0, last + 0.75));
        assert_eq!(drag(cx, upper, lower), (Some(column.clone()), column));
    }
}

#[cfg(test)]
mod search_isolation_tests {
    use super::*;

    fn test_pane(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<TerminalPane>, &mut gpui::VisualTestContext) {
        let (pane, cx) = cx.add_window_view(|_, cx| {
            TerminalPane::without_process(
                LocalShell::new("Test shell", "test-shell"),
                EventTag::new(shellune_core::SessionId::new(), 0),
                GridSize::new(80, 24),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.focus(pane.read(app).focus_handle());
        });
        cx.run_until_parked();
        (pane, cx)
    }

    fn feed_scrollback(pane: &gpui::Entity<TerminalPane>, cx: &mut gpui::VisualTestContext) {
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                let mut text = String::new();
                for index in 0..80 {
                    text.push_str(&format!("history-line-{index:03}\r\n"));
                }
                pane.feed_for_test(text.as_bytes(), cx);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn search_focused_handles_edit_and_navigation_keys_without_shell_leak(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        feed_scrollback(&pane, cx);

        // Park viewport in scrollback history.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.core.scroll(10);
                cx.notify();
            });
        });
        cx.run_until_parked();
        let parked = cx.update(|_, app| pane.read(app).display_offset());
        assert!(parked > 0, "viewport must start parked in scrollback");

        // Open search and type a query.
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.open_search(window, cx));
        });
        cx.run_until_parked();
        cx.simulate_input("abcd");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "abcd"
        );

        // Navigation and editing inside query: Left, Left, insert 'X', Delete, Home, Delete, End, Backspace.
        cx.simulate_keystrokes("left left");
        cx.simulate_input("X");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "abXcd"
        );

        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "abXd"
        );

        cx.simulate_keystrokes("home delete");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "bXd"
        );

        cx.simulate_keystrokes("end backspace");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "bX"
        );

        // Ctrl editing combinations and Tab/Up/Down/Ctrl+C/Ctrl+L must never leak to shell.
        cx.simulate_input(" foo bar");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-backspace");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "bX foo "
        );

        // Home, Ctrl+Right word jump, Ctrl+K, and Ctrl+A select-all replacement.
        cx.simulate_keystrokes("home ctrl-right");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_cursor_for_test()),
            2
        );
        cx.simulate_keystrokes("home right ctrl-k");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, app| pane.read(app).search_state().query), "b");

        cx.simulate_input(" zzq zzw");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_selection_for_test()),
            Some(0.."b zzq zzw".len())
        );
        cx.simulate_input("zzx");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "zzx"
        );

        cx.simulate_keystrokes("ctrl-e ctrl-u");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, app| pane.read(app).search_state().query), "");

        cx.simulate_keystrokes("tab up down pageup pagedown ctrl-c ctrl-l");
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new(),
            "no key pressed while search holds focus may leak to the shell"
        );
        assert_eq!(
            cx.update(|_, app| pane.read(app).display_offset()),
            parked,
            "search keys must not pull a parked viewport back to the bottom"
        );
    }

    #[gpui::test]
    async fn search_focused_blocks_image_clipboard_paste_for_local_and_remote(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        let image_requests = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let image_requests_sub = image_requests.clone();
        cx.update(|_, app| {
            app.subscribe(&pane, move |_, event: &PaneRequest, _| {
                if matches!(event, PaneRequest::PasteImage(_)) {
                    image_requests_sub.set(image_requests_sub.get() + 1);
                }
            })
            .detach();
        });

        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![0x89, b'P', b'N', b'G']);
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.open_search(window, cx));
        });
        cx.run_until_parked();

        // Local origin: must NOT send 0x16.
        cx.dispatch_action(TerminalPaste);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new(),
            "image paste while search is focused must not send 0x16 to local shell"
        );

        // Remote origin: must NOT emit PaneRequest::PasteImage.
        cx.update(|_, app| {
            pane.update(app, |pane, _| {
                pane.origin = PaneOrigin::Remote {
                    target: "host@example".to_owned(),
                };
            });
        });
        cx.dispatch_action(TerminalPaste);
        cx.run_until_parked();
        assert_eq!(
            image_requests.get(),
            0,
            "image paste while search is focused must not emit PasteImage for remote pane"
        );
    }

    #[gpui::test]
    async fn search_bar_shows_inline_ime_composition_instead_of_grid_overlay(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        feed_scrollback(&pane, cx);
        cx.update(|window, app| {
            pane.update(app, |pane, cx| {
                pane.core.scroll(8);
                pane.open_search(window, cx);
            });
        });
        cx.run_until_parked();
        let parked = cx.update(|_, app| pane.read(app).display_offset());

        cx.update(|window, app| {
            use gpui::EntityInputHandler;
            pane.update(app, |pane, cx| {
                pane.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            });
        });
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("terminal.search.composition").is_some(),
            "IME pre-edit text must render inline inside the search bar"
        );
        assert!(
            cx.debug_bounds("terminal.composition").is_none(),
            "IME pre-edit text must not draw on the terminal grid cursor while search is focused"
        );
        assert_eq!(
            cx.update(|_, app| pane.read(app).display_offset()),
            parked,
            "IME composition in search must not pull parked scrollback to the bottom"
        );

        cx.update(|window, app| {
            use gpui::EntityInputHandler;
            pane.update(app, |pane, cx| {
                pane.replace_text_in_range(None, "你好", window, cx);
            });
        });
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "你好"
        );
        assert!(cx.debug_bounds("terminal.search.composition").is_none());
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new()
        );
    }

    #[gpui::test]
    async fn alternate_screen_disables_context_menu_search_and_gates_paste(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("echo hi".to_owned()));

        // Enter alternate screen and open right-click menu.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test(b"\x1b[?1049h\x1b[Halt", cx);
                pane.menu = Some(point(px(40.0), px(40.0)));
                cx.notify();
            });
        });
        cx.run_until_parked();

        let search_center = cx
            .debug_bounds("terminal.menu.search")
            .expect("search item rendered in menu")
            .center();
        cx.simulate_click(search_center, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            !cx.update(|_, app| pane.read(app).search_state().open),
            "clicking disabled search item in alternate screen must not open search"
        );

        // If search was parked while entering alternate screen and the session has ended,
        // paste must be disabled instead of routing through the search branch.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.search_open = true;
                pane.search_focused = true;
                pane.state = PaneState::Exited {
                    report: ExitReport::Clean,
                };
                pane.menu = Some(point(px(40.0), px(40.0)));
                cx.notify();
            });
        });
        cx.run_until_parked();

        let paste_center = cx
            .debug_bounds("terminal.menu.paste")
            .expect("paste item rendered in menu")
            .center();
        cx.simulate_click(paste_center, gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).search_state().query),
            "",
            "disabled paste in alternate screen must not mutate parked search query"
        );
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new(),
            "disabled paste in exited alternate screen must not write to shell"
        );
    }

    #[gpui::test]
    async fn search_switches_use_capsule_indicators_and_scale_with_theme_metrics(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        cx.update(|window, app| {
            theme::set_zoom(theme::Zoom::Regular);
            pane.update(app, |pane, cx| pane.open_search(window, cx));
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("terminal.search.case.off").is_some());
        assert!(cx.debug_bounds("terminal.search.regex.off").is_some());
        let regular_height = cx
            .debug_bounds("terminal.search.case")
            .expect("case switch bounds")
            .size
            .height;

        cx.simulate_keystrokes("alt-c alt-r");
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal.search.case.on").is_some());
        assert!(cx.debug_bounds("terminal.search.regex.on").is_some());

        cx.update(|_, app| {
            theme::set_zoom(theme::Zoom::Comfortable);
            pane.update(app, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        let comfortable_height = cx
            .debug_bounds("terminal.search.case")
            .expect("case switch bounds at 115%")
            .size
            .height;
        assert!(
            comfortable_height > regular_height,
            "search bar controls must scale with theme::metrics(): {regular_height:?} vs {comfortable_height:?}"
        );
        theme::set_zoom(theme::Zoom::Regular);
    }

    #[gpui::test]
    async fn waiting_output_is_counted_on_an_edit_a_close_and_the_end_of_the_session(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        feed_scrollback(&pane, cx);
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.open_search(window, cx));
        });
        cx.simulate_input("history-line-07");
        cx.run_until_parked();
        let note = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, app| pane.read(app).search_state().note)
        };
        let live = |cx: &mut gpui::VisualTestContext, bytes: &[u8]| {
            cx.update(|_, app| pane.update(app, |pane, cx| pane.feed_live_for_test(bytes, cx)));
            cx.run_until_parked();
        };
        let waiting = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, app| pane.read(app).output_search_pending)
        };
        assert_eq!(
            note(cx),
            SearchNote::Position {
                position: 1,
                total: 10
            }
        );

        live(cx, b"history-line-07x\r\n");
        assert_eq!(
            note(cx),
            SearchNote::Position {
                position: 1,
                total: 11
            },
            "the first output is counted at once"
        );
        live(cx, b"history-line-07y\r\n");
        assert!(waiting(cx), "the next chunk inside the interval waits");
        assert!(matches!(note(cx), SearchNote::Updating { total: 11, .. }));

        // An edit counts at once, so no old batch is left to write over the new query.
        cx.simulate_input("y");
        cx.run_until_parked();
        assert!(!waiting(cx));
        assert_eq!(
            note(cx),
            SearchNote::Position {
                position: 1,
                total: 1
            }
        );

        // Closing drops what was waiting; reopening counts afresh.
        live(cx, b"history-line-07y\r\n");
        assert!(waiting(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!waiting(cx), "a closed bar owes no count");
        assert!(cx.update(|_, app| pane.read(app).search_flush.is_none()));
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.open_search(window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            note(cx),
            SearchNote::Position {
                position: 1,
                total: 2
            },
            "the reopened bar counts the output that arrived while it was shut"
        );

        // The session ends with output still waiting: the last batch is counted.
        live(cx, b"history-line-07y\r\n");
        assert!(waiting(cx));
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                let tag = pane.tag();
                pane.adopt_events(tag, vec![SourceEvent::Exited(ExitReport::Clean)], cx);
            });
        });
        cx.run_until_parked();
        assert!(!waiting(cx), "the end of the session settles the count");
        assert_eq!(
            note(cx),
            SearchNote::Position {
                position: 1,
                total: 3
            }
        );
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new()
        );
    }

    #[gpui::test]
    async fn scroll_bottom_pill_returns_to_live_output_without_writing_to_shell(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        feed_scrollback(&pane, cx);
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.core.scroll(12);
                cx.notify();
            });
        });
        cx.run_until_parked();

        assert!(cx.update(|_, app| pane.read(app).display_offset()) > 0);
        let pill = cx
            .debug_bounds("terminal.scroll_bottom")
            .expect("scroll_bottom_pill visible when scrolled back");
        cx.simulate_click(pill.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_, app| pane.read(app).display_offset()),
            0,
            "clicking scroll_bottom_pill must return to live bottom"
        );
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            Vec::<u8>::new(),
            "returning to live output must not write any bytes to the shell"
        );
    }

    /// A selection names cells and a hit names bytes: with wide characters before two
    /// matches on one row, the selected match must still be the current one.
    #[gpui::test]
    async fn a_selection_after_wide_characters_makes_its_own_match_current(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        // Eight wide characters fill cells 0..16 and 24 bytes; "ab" sits at cells 17
        // and 20, bytes 25 and 28.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test("中中中中中中中中 ab ab\r\n".as_bytes(), cx);
                pane.select_for_test((0, 20), (0, 21), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).selection_text_for_test()),
            Some("ab".to_owned())
        );
        cx.update(|window, app| pane.update(app, |pane, cx| pane.open_search(window, cx)));
        cx.run_until_parked();
        let (at, hits) = cx.update(|_, app| {
            let pane = pane.read(app);
            (pane.search_at, pane.search_hits.clone())
        });
        assert_eq!(hits.len(), 2, "both matches are counted: {hits:?}");
        assert_eq!(
            at, 1,
            "the selected (second) match is current, got {hits:?}"
        );
    }

    /// The same rule for a selection whose row has scrolled out of the viewport.
    #[gpui::test]
    async fn a_selection_above_the_viewport_after_wide_characters_keeps_its_match(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test("中中中中中中中中 ab ab\r\n".as_bytes(), cx);
                pane.select_for_test((0, 20), (0, 21), cx);
                let mut lines = String::new();
                for index in 0..60 {
                    lines.push_str(&format!("filler-{index:02}\r\n"));
                }
                pane.feed_for_test(lines.as_bytes(), cx);
                pane.core.scroll_to_bottom();
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).selection_text_for_test()),
            Some("ab".to_owned())
        );
        let before = cx.update(|_, app| pane.read(app).display_offset());
        cx.update(|window, app| pane.update(app, |pane, cx| pane.open_search(window, cx)));
        cx.run_until_parked();
        let (at, hits, parked) = cx.update(|_, app| {
            let pane = pane.read(app);
            (pane.search_at, pane.search_hits.clone(), pane.search_scroll)
        });
        assert_eq!(hits.len(), 2, "both matches are counted: {hits:?}");
        assert_eq!(
            at, 1,
            "the selected (second) match is current, got {hits:?}"
        );
        assert_eq!(before, 0);
        assert!(
            parked.is_none(),
            "the viewport the bar returns to is the live bottom it opened on"
        );
    }

    /// On a full-screen program the search chord is the program's key, not a no-op.
    #[gpui::test]
    async fn the_search_chord_reaches_a_full_screen_program(cx: &mut gpui::TestAppContext) {
        let (pane, cx) = test_pane(cx);
        cx.update(|_, app| {
            app.bind_keys(crate::app::key_bindings(
                crate::app::nav::Platform::current(),
            ));
        });
        let chord = crate::app::nav::Platform::current()
            .search_keystroke()
            .to_owned();
        // On the primary screen the chord opens the bar and writes nothing.
        cx.simulate_keystrokes(&chord);
        cx.run_until_parked();
        assert!(cx.update(|_, app| pane.read(app).search_open));
        assert!(cx.update(|_, app| pane.read(app).sent().is_empty()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|_, app| pane.read(app).search_open));

        cx.update(|_, app| {
            pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049h", cx));
        });
        cx.run_until_parked();
        let before = cx.update(|_, app| pane.read(app).sent().to_vec());
        cx.simulate_keystrokes(&chord);
        cx.run_until_parked();
        assert!(!cx.update(|_, app| pane.read(app).search_open));
        let after = cx.update(|_, app| pane.read(app).sent().to_vec());
        // Ctrl+Shift+F has a terminal encoding and is the program's; a Command chord
        // has none on macOS, so there the program simply receives nothing.
        if crate::app::nav::Platform::current() == crate::app::nav::Platform::MacOs {
            assert_eq!(after, before, "a Command chord writes nothing");
        } else {
            assert!(
                after.len() > before.len(),
                "the chord {chord} must reach the full-screen program, sent {after:?}"
            );
        }
    }

    #[gpui::test]
    async fn horizontal_scroll_wheel_reports_66_and_67_in_mouse_mode(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                // Enable click reporting (1000) + SGR mouse (1006).
                pane.feed_for_test(b"\x1b[?1000h\x1b[?1006h", cx);
            });
        });
        cx.run_until_parked();

        let center = cx
            .debug_bounds("terminal.row.0")
            .expect("terminal grid laid out")
            .center();
        let cell = cx.update(|_, app| pane.read(app).cell_size());

        // Positive delta.x -> WheelLeft (66).
        cx.simulate_event(ScrollWheelEvent {
            position: center,
            delta: ScrollDelta::Lines(point(1.0, 0.0)),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.run_until_parked();
        let sent = String::from_utf8(cx.update(|_, app| pane.read(app).sent().to_vec()))
            .expect("SGR mouse sequence is ASCII");
        assert!(
            sent.contains("\x1b[<66;"),
            "positive horizontal scroll must report WheelLeft (66), got {sent:?}"
        );

        // Negative delta.x in pixels (sub-cell then completing a whole cell) -> WheelRight (67).
        cx.simulate_event(ScrollWheelEvent {
            position: center,
            delta: ScrollDelta::Pixels(point(px(-0.6 * cell.width), px(0.0))),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Started,
        });
        cx.simulate_event(ScrollWheelEvent {
            position: center,
            delta: ScrollDelta::Pixels(point(px(-0.6 * cell.width), px(0.0))),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.run_until_parked();
        let sent = String::from_utf8(cx.update(|_, app| pane.read(app).sent().to_vec()))
            .expect("SGR mouse sequence is ASCII");
        assert!(
            sent.contains("\x1b[<67;"),
            "negative horizontal scroll must accumulate and report WheelRight (67), got {sent:?}"
        );

        // Shift suppresses mouse reporting.
        let before_shift = cx.update(|_, app| pane.read(app).sent().len());
        cx.simulate_event(ScrollWheelEvent {
            position: center,
            delta: ScrollDelta::Lines(point(2.0, 0.0)),
            modifiers: gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().len()),
            before_shift,
            "Shift+wheel must not send horizontal mouse reports"
        );
    }

    #[gpui::test]
    async fn viewport_layout_and_font_size_changes_propagate_real_pixel_sizes(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        let (grid, cell) = cx.update(|_, app| {
            let pane = pane.read(app);
            (pane.grid(), pane.cell_size())
        });
        assert!(
            grid.pixel_width > 0 && grid.pixel_height > 0,
            "laid-out pane must compute non-zero PTY pixel dimensions, got {grid:?}"
        );
        let expected_w = (grid.cols as f32 * cell.width).round() as u16;
        let expected_h = (grid.rows as f32 * cell.height).round() as u16;
        assert_eq!(grid.pixel_width, expected_w);
        assert_eq!(grid.pixel_height, expected_h);
        let ssh_pty = pty_size(grid);
        assert_eq!(ssh_pty.pixel_width, expected_w);
        assert_eq!(ssh_pty.pixel_height, expected_h);

        // Changing font size recomputes grid and pixel dimensions.
        let before = grid;
        cx.update(|_, app| {
            pane.update(app, |pane, cx| pane.set_font_size(22.0, cx));
        });
        cx.run_until_parked();
        let (after, after_cell) = cx.update(|_, app| {
            let pane = pane.read(app);
            (pane.grid(), pane.cell_size())
        });
        assert_ne!(after, before);
        assert_eq!(
            after.pixel_width,
            (after.cols as f32 * after_cell.width).round() as u16
        );
        assert_eq!(
            after.pixel_height,
            (after.rows as f32 * after_cell.height).round() as u16
        );
    }

    #[test]
    fn t5_terminal_font_resolution_and_missing_font_fallback() {
        let installed = vec![
            monospace_family().to_owned(),
            "JetBrains Mono".to_owned(),
            "Noto Sans CJK SC".to_owned(),
        ];

        // Default when nothing custom is set.
        let default = resolve_terminal_font(None, None, false, &installed);
        assert_eq!(default.primary, monospace_family());
        assert!(!default.primary_missing);
        assert!(!default.cjk_missing);

        // Installed Nerd Font + installed CJK fallback + system monospace trailing fallback.
        let custom = resolve_terminal_font(
            Some("  JetBrains Mono "),
            Some("Noto Sans CJK SC"),
            true,
            &installed,
        );
        assert_eq!(custom.primary, "JetBrains Mono");
        assert!(!custom.primary_missing);
        assert!(!custom.cjk_missing);
        assert_eq!(
            custom.fallbacks,
            vec!["Noto Sans CJK SC".to_owned(), monospace_family().to_owned()]
        );

        // Missing primary + missing CJK fall back cleanly without crashing.
        let missing = resolve_terminal_font(
            Some("DefinitelyNotInstalledFont"),
            Some("MissingCJKFont"),
            false,
            &installed,
        );
        assert_eq!(missing.primary, monospace_family());
        assert!(missing.primary_missing);
        assert!(missing.cjk_missing);
        assert!(missing.fallbacks.is_empty());
    }

    /// Ligatures are written out in both states, on the face and its fallbacks alike,
    /// so a face whose defaults include `calt` is not joined while the switch is off
    /// (R9).
    #[test]
    fn ligature_features_are_explicit_in_both_states() {
        let features = |font: &gpui::Font| font.features.tag_value_list().to_vec();
        let all = |value: u32| {
            vec![
                ("liga".to_owned(), value),
                ("clig".to_owned(), value),
                ("calt".to_owned(), value),
            ]
        };
        let off = resolve_terminal_font(Some("JetBrains Mono"), None, false, &[]);
        assert_eq!(
            features(&off.to_gpui_font()),
            all(0),
            "off lowers every ligature feature DirectWrite would otherwise add at 1"
        );
        let on = resolve_terminal_font(Some("JetBrains Mono"), None, true, &[]);
        let font = on.to_gpui_font();
        assert_eq!(features(&font), all(1));
        assert!(font.fallbacks.is_some(), "the fallback chain is kept");
        assert_eq!(
            features(&ResolvedTerminalFont::default().to_gpui_font()),
            all(0),
            "a fresh pane draws without ligatures"
        );
    }

    #[test]
    fn r12_normalize_installed_fonts_dedups_and_sorts_case_insensitively() {
        let raw = vec![
            "  JetBrains Mono ".to_owned(),
            "".to_owned(),
            "   ".to_owned(),
            "arial".to_owned(),
            "jetbrains mono".to_owned(),
            "PingFang SC".to_owned(),
            "Cascadia Code".to_owned(),
        ];
        let normalized = normalize_installed_fonts(&raw);
        assert_eq!(
            normalized,
            vec![
                "arial".to_owned(),
                "Cascadia Code".to_owned(),
                "JetBrains Mono".to_owned(),
                "PingFang SC".to_owned(),
            ]
        );
    }

    #[test]
    fn font_cache_reuses_snapshot_and_updates_on_explicit_refresh() {
        let cache = InstalledFontsCache::new();
        let calls = std::cell::Cell::new(0usize);
        assert_eq!(cache.current_rev(), 0);

        let (first, rev1) = cache.get_or_init(|| {
            calls.set(calls.get() + 1);
            vec!["  JetBrains Mono ".to_owned(), "arial".to_owned()]
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(rev1, 1);
        assert_eq!(cache.current_rev(), rev1);
        assert_eq!(
            *first,
            vec!["arial".to_owned(), "JetBrains Mono".to_owned()]
        );

        // Repeated calls reuse the cached Arc without re-enumerating OS fonts.
        let (second, rev2) = cache.get_or_init(|| {
            calls.set(calls.get() + 1);
            vec!["Should Not Run".to_owned()]
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(rev2, rev1);
        assert_eq!(cache.current_rev(), rev1);
        assert!(std::sync::Arc::ptr_eq(&first, &second));

        // Simulate a sibling window/pane tracking the last validated cache revision.
        let mut sibling_seen_rev = rev2;
        let mut sibling_resolved =
            resolve_terminal_font(Some("Cascadia Code"), None, false, &second);
        assert!(sibling_resolved.primary_missing);

        // Explicit refresh re-enumerates OS fonts, updates the list, and advances revision.
        let (refreshed, rev3) = cache.refresh(|| {
            calls.set(calls.get() + 1);
            vec![
                "JetBrains Mono".to_owned(),
                "Cascadia Code".to_owned(),
                "cascadia code".to_owned(),
            ]
        });
        assert_eq!(calls.get(), 2);
        assert!(rev3 > rev1);
        assert_eq!(cache.current_rev(), rev3);
        assert!(!std::sync::Arc::ptr_eq(&first, &refreshed));
        assert_eq!(
            *refreshed,
            vec!["Cascadia Code".to_owned(), "JetBrains Mono".to_owned()]
        );

        // Sibling sees atomic revision advance and re-validates from cache without another OS scan.
        assert_ne!(sibling_seen_rev, cache.current_rev());
        let (synced, rev4) = cache.get_or_init(|| {
            calls.set(calls.get() + 1);
            vec![]
        });
        assert_eq!(calls.get(), 2);
        assert_eq!(rev4, rev3);
        assert!(std::sync::Arc::ptr_eq(&refreshed, &synced));
        sibling_seen_rev = rev4;
        sibling_resolved = resolve_terminal_font(Some("Cascadia Code"), None, false, &synced);
        assert_eq!(sibling_seen_rev, cache.current_rev());
        assert!(!sibling_resolved.primary_missing);
    }

    #[test]
    fn terminal_padding_round_trips_and_scales_margins() {
        for preset in TerminalPadding::ALL {
            assert_eq!(TerminalPadding::from_id(preset.id()), Some(preset));
        }
        assert_eq!(TerminalPadding::from_id("unknown"), None);

        let compact = TerminalPadding::Compact.margins();
        let regular = TerminalPadding::Regular.margins();
        let relaxed = TerminalPadding::Relaxed.margins();
        assert!(compact.left < regular.left && regular.left < relaxed.left);
        assert!(compact.top < regular.top && regular.top < relaxed.top);
        assert!(compact.right < regular.right && regular.right < relaxed.right);
        assert!(compact.bottom < regular.bottom && regular.bottom < relaxed.bottom);
    }

    #[test]
    fn r12_font_catalog_classifies_primary_and_cjk_without_false_positives() {
        let installed = vec![
            "Arial".to_owned(),
            "Info Sans".to_owned(),
            "Bradley Hand".to_owned(),
            "Apple Chancery".to_owned(),
            "Hanken Grotesk".to_owned(),
            "JetBrains Mono".to_owned(),
            "MesloLGS NF".to_owned(),
            "Iosevka Term".to_owned(),
            "PingFang SC".to_owned(),
            "Noto Sans CJK SC".to_owned(),
            "Sarasa Mono SC".to_owned(),
            "Times New Roman".to_owned(),
            monospace_family().to_owned(),
        ];

        // Primary groups monospace / Nerd Fonts ahead of general system fonts, with presets first.
        let primary = filter_font_candidates(&installed, "", TerminalFontKind::Primary);
        assert!(primary.include_system_default);
        assert_eq!(primary.custom_entry, None);
        assert_eq!(
            primary.recommended.first().map(String::as_str),
            Some("JetBrains Mono")
        );
        assert!(primary.recommended.iter().any(|f| f == "MesloLGS NF"));
        assert!(primary.recommended.iter().any(|f| f == "Iosevka Term"));
        assert!(primary.recommended.iter().any(|f| f == "Sarasa Mono SC"));
        assert!(primary.recommended.iter().any(|f| f == monospace_family()));
        assert!(
            !primary.recommended.iter().any(|f| f == "Info Sans"),
            "\"Info Sans\" must not false-positive on the NF token"
        );
        assert!(primary.other.iter().any(|f| f == "Arial"));
        assert!(primary.other.iter().any(|f| f == "Info Sans"));
        assert!(primary.other.iter().any(|f| f == "Times New Roman"));
        assert_eq!(primary.option_at(0), Some(FontPickerOption::SystemDefault));
        assert_eq!(
            primary.option_at(1),
            Some(FontPickerOption::Installed("JetBrains Mono".to_owned()))
        );
        // scroll_child_index accounts for section headers before recommended (+1) and other (+2).
        assert_eq!(primary.scroll_child_index(0), 0);
        assert_eq!(primary.scroll_child_index(1), 2);
        let first_other_opt = 1 + primary.recommended.len();
        assert_eq!(
            primary.scroll_child_index(first_other_opt),
            first_other_opt + 2
        );

        // CJK groups CJK fonts ahead of non-CJK fonts and does not misclassify Latin "han" names.
        let cjk = filter_font_candidates(&installed, "", TerminalFontKind::Cjk);
        assert!(cjk.include_system_default);
        assert!(cjk.recommended.iter().any(|f| f == "PingFang SC"));
        assert!(cjk.recommended.iter().any(|f| f == "Noto Sans CJK SC"));
        assert!(cjk.recommended.iter().any(|f| f == "Sarasa Mono SC"));
        assert!(!cjk.recommended.iter().any(|f| f == "JetBrains Mono"));
        for latin in ["Bradley Hand", "Apple Chancery", "Hanken Grotesk"] {
            assert!(
                !cjk.recommended.iter().any(|f| f == latin),
                "{latin} must not be classified as CJK"
            );
            assert!(cjk.other.iter().any(|f| f == latin));
        }
        assert!(cjk.other.iter().any(|f| f == "Arial"));
    }

    #[test]
    fn r12_font_catalog_multi_token_filtering_and_custom_fallback() {
        let installed = vec![
            "JetBrains Mono".to_owned(),
            "Noto Sans CJK SC".to_owned(),
            "Maple Mono NF CN".to_owned(),
            "Arial".to_owned(),
        ];

        // Short queries and "mono" do not hijack index 0 with SystemDefault.
        for query in ["m", "de", "mono"] {
            let res = filter_font_candidates(&installed, query, TerminalFontKind::Primary);
            assert!(
                !res.include_system_default,
                "query {query:?} must not prepend SystemDefault"
            );
        }
        // Explicit "default" or "默认" queries still surface SystemDefault.
        assert!(
            filter_font_candidates(&installed, "default", TerminalFontKind::Primary)
                .include_system_default
        );
        assert!(
            filter_font_candidates(&installed, "默认", TerminalFontKind::Primary)
                .include_system_default
        );

        // Multi-token search matches installed font and offers custom entry only when not an exact match.
        let filtered = filter_font_candidates(&installed, "noto sc", TerminalFontKind::Cjk);
        assert!(!filtered.include_system_default);
        assert_eq!(filtered.recommended, vec!["Noto Sans CJK SC".to_owned()]);
        assert!(filtered.other.is_empty());
        assert_eq!(filtered.custom_entry, Some("noto sc".to_owned()));
        assert_eq!(filtered.total_selectable(), 2);
        assert_eq!(
            filtered.option_at(0),
            Some(FontPickerOption::Installed("Noto Sans CJK SC".to_owned()))
        );
        assert_eq!(
            filtered.option_at(1),
            Some(FontPickerOption::Custom("noto sc".to_owned()))
        );
        // Header before recommended shifts option 0 -> child 1 and custom option 1 -> child 2.
        assert_eq!(filtered.scroll_child_index(0), 1);
        assert_eq!(filtered.scroll_child_index(1), 2);

        // Exact case-insensitive match suppresses redundant custom fallback row.
        let exact = filter_font_candidates(&installed, "jetbrains mono", TerminalFontKind::Primary);
        assert_eq!(exact.recommended, vec!["JetBrains Mono".to_owned()]);
        assert_eq!(exact.custom_entry, None);
        assert_eq!(exact.total_selectable(), 1);

        // Uninstalled query exposes only the custom fallback row.
        let missing =
            filter_font_candidates(&installed, "Berkeley Mono", TerminalFontKind::Primary);
        assert!(missing.recommended.is_empty());
        assert!(missing.other.is_empty());
        assert_eq!(missing.custom_entry, Some("Berkeley Mono".to_owned()));
        assert_eq!(
            missing.option_at(0),
            Some(FontPickerOption::Custom("Berkeley Mono".to_owned()))
        );
    }

    #[test]
    fn t5_terminal_themes_preserve_truecolor_and_round_trip_ids() {
        let mut seen_ids = std::collections::HashSet::new();
        for scheme in theme::TerminalScheme::ALL {
            assert!(seen_ids.insert(scheme.id()), "duplicate id {}", scheme.id());
            assert_eq!(theme::TerminalScheme::from_id(scheme.id()), Some(scheme));
            let pal = scheme.palette(theme::Appearance::Dark);
            assert_ne!(pal.foreground, pal.background, "{scheme:?}");
            // Explicit TrueColor values not matching default slots pass through untouched.
            assert_eq!(
                theme::terminal_color_in_palette(0x12_34_56, &pal),
                0x12_34_56
            );
            // Default dark background slot maps to the theme's background.
            assert_eq!(
                theme::terminal_color_in_palette(0x0e_10_14, &pal),
                pal.background
            );
        }
        assert_eq!(
            theme::TerminalScheme::TokyoNight
                .palette(theme::Appearance::Dark)
                .background,
            0x1a_1b_26
        );
        assert_eq!(
            theme::TerminalScheme::CatppuccinLatte.appearance(theme::Appearance::Dark),
            theme::Appearance::Light
        );
        assert_eq!(
            theme::TerminalScheme::SolarizedLight.appearance(theme::Appearance::Dark),
            theme::Appearance::Light
        );
    }

    #[gpui::test]
    async fn latest_completed_block_since_waits_for_new_running_block_to_finish(
        cx: &mut gpui::TestAppContext,
    ) {
        let (pane, cx) = test_pane(cx);
        let initial_completed =
            cx.update(|_, app| pane.read(app).terminal_progress().completed_blocks);
        assert_eq!(initial_completed, 0);

        // First command completes with exit code 0.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test(
                    b"\x1b]133;A\x07$ \x1b]133;B\x07echo first\r\n\x1b]133;C\x07first\r\n\x1b]133;D;0\x07",
                    cx,
                );
            });
        });
        cx.run_until_parked();

        let after_first = cx.update(|_, app| {
            let pane = pane.read(app);
            let progress = pane.terminal_progress();
            assert_eq!(progress.completed_blocks, 1);
            let completed = pane
                .latest_completed_block_since(initial_completed)
                .expect("first completed block is returned");
            assert_eq!(completed.command.trim(), "echo first");
            assert_eq!(completed.status, BlockStatus::Exited(0));
            progress
        });

        // Second command starts running and streams output without finishing yet.
        // Even though `block_generation` advances, `latest_completed_block_since` must
        // return `None` rather than surfacing the stale first completed block.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test(
                    b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 5\r\n\x1b]133;C\x07still running...\r\n",
                    cx,
                );
            });
        });
        cx.run_until_parked();

        cx.update(|_, app| {
            let pane = pane.read(app);
            let progress = pane.terminal_progress();
            assert!(
                progress.block_generation > after_first.block_generation,
                "starting a running block advances block_generation"
            );
            assert_eq!(progress.completed_blocks, after_first.completed_blocks);
            assert_eq!(
                pane.latest_completed_block_since(after_first.completed_blocks),
                None,
                "must not return prior finished block while new command is still running"
            );
        });

        // Second command finishes with exit code 7.
        cx.update(|_, app| {
            pane.update(app, |pane, cx| {
                pane.feed_for_test(b"done\r\n\x1b]133;D;7\x07", cx);
            });
        });
        cx.run_until_parked();

        cx.update(|_, app| {
            let pane = pane.read(app);
            let progress = pane.terminal_progress();
            assert_eq!(progress.completed_blocks, 2);
            let completed = pane
                .latest_completed_block_since(after_first.completed_blocks)
                .expect("second completed block is returned once D marker arrives");
            assert_eq!(completed.command.trim(), "sleep 5");
            assert_eq!(completed.status, BlockStatus::Exited(7));
        });
    }
}

/// Whether a window title is only the path of the program the console started.
///
/// Windows' pseudo console names every new console after the executable it runs
/// (`C:\WINDOWS\system32\cmd.exe`, optionally behind an elevation prefix). That says
/// nothing the automatic tab name does not already say better, so such a title is
/// treated as no title at all and the tab keeps its own name.
fn is_console_default_title(title: &str) -> bool {
    let path = title
        .split_once(": ")
        .filter(|(prefix, _)| !prefix.contains(['\\', '/']))
        .map_or(title, |(_, rest)| rest);
    let bytes = path.as_bytes();
    let rooted = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let lower = path.to_ascii_lowercase();
    rooted
        && [".exe", ".com", ".bat", ".cmd"]
            .iter()
            .any(|extension| lower.ends_with(extension))
}

#[cfg(test)]
mod console_title_tests {
    use super::is_console_default_title;

    #[test]
    fn a_console_named_after_its_program_path_is_no_title() {
        assert!(is_console_default_title(r"C:\WINDOWS\system32\cmd.exe"));
        assert!(is_console_default_title(
            r"C:\Program Files\Git\bin\bash.exe"
        ));
        assert!(is_console_default_title(
            r"Administrator: C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe"
        ));
        assert!(is_console_default_title(
            r"管理员: C:\WINDOWS\system32\cmd.exe"
        ));
    }

    #[test]
    fn a_title_a_program_chose_is_kept() {
        assert!(!is_console_default_title("✳ Claude Code"));
        assert!(!is_console_default_title(
            r"C:\WINDOWS\system32\cmd.exe - vim"
        ));
        assert!(!is_console_default_title("vim notes.txt"));
        assert!(!is_console_default_title("~/src: zsh"));
    }

    #[test]
    fn ligature_features_reuses_cached_arc_for_each_state() {
        let off_a = super::ligature_features(false);
        let off_b = super::ligature_features(false);
        let on_a = super::ligature_features(true);
        let on_b = super::ligature_features(true);
        assert!(std::sync::Arc::ptr_eq(&off_a.0, &off_b.0));
        assert!(std::sync::Arc::ptr_eq(&on_a.0, &on_b.0));
        assert!(!std::sync::Arc::ptr_eq(&off_a.0, &on_a.0));
    }
}
