//! Terminal state, input encoding and the local PTY for Shellune (R2, R8).
//!
//! The crate exists so that the risky parts of a terminal — escape sequence
//! parsing, colour resolution, cursor placement, selection, scrollback, resize and
//! the PTY process itself — can be tested without a window, and so that the local
//! and (later) remote terminals share one implementation instead of drifting apart.
//!
//! * [`core`] owns the grid and turns bytes into a snapshot a view can draw;
//! * [`blocks`] records command blocks from OSC 133 / OSC 633 markers only;
//! * [`input`] turns keys and pasted text into the bytes a program reads;
//! * [`kitty`] reads Kitty graphics commands and the images they carry;
//! * [`mouse`] turns pointer events into the reports a program asked for;
//! * [`output_lines`] keeps the recent output as plain text lines for login scripts
//!   and triggers;
//! * [`metrics`] decides how many cells fit in an area and how large the font may be;
//! * [`palette`] resolves named, indexed and direct colours;
//! * [`pty`] starts a real shell and reports its output, its size changes and its
//!   exit status;
//! * [`session_log`] writes a terminal's output to a file while it runs, with the
//!   session's secrets masked;
//! * [`shell`] lists the shells that actually exist on this machine;
//! * [`sysmon`] samples this machine's resources, processes and local containers
//!   for the monitor panel;
//! * [`shell_integration`] loads the command-block hooks into a local shell or an
//!   SSH session without touching the user's own startup files.
//!
//! Nothing here depends on GPUI, so a failure in this crate is a terminal problem
//! and never a rendering problem.

pub mod blocks;
pub mod charset;
pub mod core;
pub mod highlight;
pub mod input;
pub mod kitty;
pub mod metrics;
pub mod mouse;
pub mod output_lines;
pub mod palette;
pub mod pty;
pub mod session_log;
pub mod shell;
pub mod shell_integration;
pub mod sixel;
pub mod sysmon;

pub use alacritty_terminal::index::Side;
pub use alacritty_terminal::selection::SelectionType;
pub use alacritty_terminal::term::TermMode;
pub use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Rgb};
pub use blocks::{
    BlockFilter, BlockStatus, CommandBlock, CommandBlockId, CopyPart,
    DEFAULT_HISTORY_SUGGEST_MAX_LEN, DEFAULT_HISTORY_SUGGEST_MIN_LEN, HistoryCompletionBounds,
    MAX_HISTORY_SUGGEST_MAX_LEN, MAX_HISTORY_SUGGEST_MIN_LEN, MAX_KITTY_COMMAND_BYTES,
    MAX_NOTICE_BODY, MAX_NOTICE_TITLE, MAX_SIXEL_BYTES, MIN_HISTORY_SUGGEST_MAX_LEN,
    MIN_HISTORY_SUGGEST_MIN_LEN, ProgramNotice, RerunCheck, WorkingDirectory,
};
pub use charset::{CharsetDecoder, TerminalCharset, encode_charset_text};
pub use core::{
    BoundedTerminalText, CellAttributes, DEFAULT_SCROLLBACK, DetectedLink, FinishedCommand,
    HistoryMatch, LinkKind, MAX_FINISHED_COMMAND, MAX_IMAGE_BYTES, MAX_SCROLLBACK, MIN_SCROLLBACK,
    PathCompletionToken, PathLink, PathTokenQuote, RenderedCell, RenderedCursor, RenderedRow,
    RowLink, SIXEL_DA1, ShownPalette, Snapshot, TerminalCore, TerminalEffects, TitleUpdate,
    VisibleImage, parse_cursor_shape, sanitize_scrollback,
};
pub use highlight::{
    CUSTOM_HIGHLIGHT_REGEX_SIZE_LIMIT, CUSTOM_HIGHLIGHT_SET_SIZE_LIMIT, CompiledCustomRules,
    CustomHighlightCompileError, LinkRefusal, PathMatch, UserHighlight, custom_highlight_colour,
    osc8_target_allowed, path_at, paths, trigger_colour, validate_custom_highlight_rule,
};
pub use input::{
    BackspaceMode, DeleteMode, EnterMode, InputPolicy, Key, KeyModifiers, encode_key,
    encode_key_with_policy, encode_paste, encode_paste_with_policy, encode_text,
    encode_text_with_policy, normalize_received_lf, paste_needs_confirmation, paste_preview,
};
pub use kitty::{KittyError, MAX_KITTY_SIDE, MAX_KITTY_TRANSFER_BYTES};
pub use metrics::{
    CellSize, DEFAULT_FONT_SIZE, FONT_SIZE_STEP, GridSize, LINE_HEIGHT_RATIO, MAX_FONT_SIZE,
    MAX_LINE_HEIGHT_RATIO, MIN_FONT_SIZE, MIN_LINE_HEIGHT_RATIO, MONOSPACE_ADVANCE_RATIO, grid_for,
    line_height_for, sanitize_font_size, sanitize_line_height_ratio, step_font_size,
};
pub use mouse::{
    MouseAction, MouseButton, MouseModifiers, encode_alternate_scroll, encode_mouse,
    mouse_reporting,
};
pub use output_lines::{DEFAULT_OUTPUT_LINES_BYTES, OutputLines, OutputUpdate};
pub use palette::{
    ANSI, BACKGROUND, CURSOR, FOREGROUND, dim, from_rgb_u32, indexed, indexed_in, named_color,
    named_color_in, resolve, resolve_in, to_hex, to_rgb_u32,
};
pub use pty::{
    ExitReport, LocalSession, OutputReady as LocalOutputReady, PtyEvent, ShellLaunchError,
    TERM_VALUE,
};
pub use session_log::{LogFormat, LogMask, LogReport, MASK, PlainText, SessionLog};
pub use shell::{
    ShellProbe, WslDistribution, discover, discover_from, discover_with, platform_default,
    program_exists, windows_extra_shells,
};
pub use shell_integration::{
    HostOs, IntegratedShell, ShellIntegration, powershell_encoded_command, ssh_bootstrap_command,
};
pub use sysmon::{LocalContainerCli, LocalContainerCommand, LocalMonitor, probe_local_containers};
