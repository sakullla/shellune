//! Cell metrics, grid fitting and font size steps (R8).
//!
//! The PTY, the terminal grid and the view have to agree on how many columns and
//! rows a given window area holds: the grid decides where text wraps, and the PTY
//! decides where the shell wraps. Both are told the same number, and that number
//! is computed here — once, from the same cell size — instead of being guessed in
//! the view.
//!
//! Font size is a user preference with a hard floor and ceiling: the grid never
//! becomes zero cells wide, and text cannot be shrunk to something unreadable.

use alacritty_terminal::grid::Dimensions;

/// Font size a new terminal starts with.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;

/// Smallest font size the controls reach.
pub const MIN_FONT_SIZE: f32 = 9.0;

/// Largest font size the controls reach.
pub const MAX_FONT_SIZE: f32 = 28.0;

/// One press of the size control.
pub const FONT_SIZE_STEP: f32 = 1.0;

/// Narrowest grid that can still show a prompt.
pub const MIN_COLUMNS: usize = 2;

/// Shortest grid that can still show a line.
pub const MIN_ROWS: usize = 1;

/// Advance of one cell relative to the font size.
///
/// A monospace face advances by roughly 0.6em; the exact value is measured from
/// the font when a window is available, and this ratio is the fallback for tests
/// and for the first frame.
pub const MONOSPACE_ADVANCE_RATIO: f32 = 0.6;

/// Line box height relative to the font size.
pub const LINE_HEIGHT_RATIO: f32 = 1.25;

/// Tightest line-height ratio the controls allow.
pub const MIN_LINE_HEIGHT_RATIO: f32 = 1.0;

/// Loosest line-height ratio the controls allow.
pub const MAX_LINE_HEIGHT_RATIO: f32 = 1.8;

/// Size of one character cell in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellSize {
    /// Horizontal advance.
    pub width: f32,
    /// Line height.
    pub height: f32,
}

impl CellSize {
    /// The size a font size implies when the advance is not measured, using the
    /// default [`LINE_HEIGHT_RATIO`].
    #[must_use]
    pub fn for_font_size(font_size: f32) -> Self {
        Self::for_font_size_with_line_height(font_size, LINE_HEIGHT_RATIO)
    }

    /// The size a font size and line-height ratio imply when the advance is not
    /// measured.
    ///
    /// Non-finite ratios fall back to [`LINE_HEIGHT_RATIO`]; out-of-range ratios
    /// clamp to [`MIN_LINE_HEIGHT_RATIO`]..=[`MAX_LINE_HEIGHT_RATIO`].
    #[must_use]
    pub fn for_font_size_with_line_height(font_size: f32, line_height_ratio: f32) -> Self {
        Self {
            width: font_size * MONOSPACE_ADVANCE_RATIO,
            height: line_height_for(font_size, line_height_ratio),
        }
    }

    /// The same cell with non-positive or non-finite values replaced, so a caller
    /// can divide.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            width: if self.width.is_finite() && self.width > 0.0 {
                self.width
            } else {
                1.0
            },
            height: if self.height.is_finite() && self.height > 0.0 {
                self.height
            } else {
                1.0
            },
        }
    }
}

impl Default for CellSize {
    fn default() -> Self {
        Self::for_font_size(DEFAULT_FONT_SIZE)
    }
}

/// Grid dimensions: how many cells the terminal has, plus optional pixel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    /// Columns, at least `MIN_COLUMNS`.
    pub cols: usize,
    /// Rows, at least `MIN_ROWS`.
    pub rows: usize,
    /// Grid width in pixels (`cols * cell_width`), or `0` before layout.
    pub pixel_width: u16,
    /// Grid height in pixels (`rows * cell_height`), or `0` before layout.
    pub pixel_height: u16,
}

impl GridSize {
    /// A grid clamped to the smallest usable size, with `0x0` pixels until laid out.
    #[must_use]
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols: cols.max(MIN_COLUMNS),
            rows: rows.max(MIN_ROWS),
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    /// The same grid with explicit pixel dimensions attached.
    #[must_use]
    pub fn with_pixels(self, pixel_width: u16, pixel_height: u16) -> Self {
        Self {
            pixel_width,
            pixel_height,
            ..self
        }
    }

    /// The size a terminal starts with before a window has been measured.
    #[must_use]
    pub fn initial() -> Self {
        Self {
            cols: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    /// The same grid with both cell dimensions clamped and its pixel size kept.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self::new(self.cols, self.rows).with_pixels(self.pixel_width, self.pixel_height)
    }

    /// Total cells, used by the view to size what it draws.
    #[must_use]
    pub fn cells(self) -> usize {
        self.cols * self.rows
    }
}

impl Default for GridSize {
    fn default() -> Self {
        Self::initial()
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// How many cells fit in an area, rounded down.
///
/// Rounding down is the important part: a partial cell is not usable, and telling
/// the PTY about a column the view cannot draw would put the shell cursor outside
/// the visible grid.
#[must_use]
pub fn grid_for(available_width: f32, available_height: f32, cell: CellSize) -> GridSize {
    let cell = cell.sanitized();
    if !available_width.is_finite() || !available_height.is_finite() {
        return GridSize::initial();
    }
    let cols = (available_width / cell.width).floor().max(0.0) as usize;
    let rows = (available_height / cell.height).floor().max(0.0) as usize;
    let grid = GridSize::new(cols, rows);
    if available_width <= 0.0 || available_height <= 0.0 {
        return grid;
    }
    let pixel_width = (grid.cols as f32 * cell.width)
        .round()
        .clamp(0.0, f32::from(u16::MAX)) as u16;
    let pixel_height = (grid.rows as f32 * cell.height)
        .round()
        .clamp(0.0, f32::from(u16::MAX)) as u16;
    grid.with_pixels(pixel_width, pixel_height)
}

/// The font size one step up or down, clamped to the allowed range.
#[must_use]
pub fn step_font_size(current: f32, larger: bool) -> f32 {
    let current = sanitize_font_size(current);
    let next = if larger {
        current + FONT_SIZE_STEP
    } else {
        current - FONT_SIZE_STEP
    };
    next.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

/// A font size brought into the allowed range.
#[must_use]
pub fn sanitize_font_size(size: f32) -> f32 {
    if !size.is_finite() {
        return DEFAULT_FONT_SIZE;
    }
    size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

/// A line-height ratio brought into the allowed range.
#[must_use]
pub fn sanitize_line_height_ratio(ratio: f32) -> f32 {
    if !ratio.is_finite() {
        return LINE_HEIGHT_RATIO;
    }
    ratio.clamp(MIN_LINE_HEIGHT_RATIO, MAX_LINE_HEIGHT_RATIO)
}

/// Unsnapped logical line height for `font_size` at `line_height_ratio`.
#[must_use]
pub fn line_height_for(font_size: f32, line_height_ratio: f32) -> f32 {
    font_size * sanitize_line_height_ratio(line_height_ratio)
}
