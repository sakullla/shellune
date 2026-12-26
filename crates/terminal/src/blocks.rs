//! Command blocks from explicit shell-integration markers (R5).
//!
//! A block exists only because a shell emitted an OSC 133 or OSC 633 sequence:
//! prompt start (`A`), input start (`B`), output start (`C`), command end (`D`),
//! or an explicit command line (`E`). Prompt text is not scanned, and a process
//! exit status is never read here. A missing or unreadable exit code stays
//! unknown; it is not success.
//!
//! Nothing in this module writes a shell startup file. Recognising markers is
//! not an installer.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::core::{Matcher, SearchFailure, SearchOptions};

/// Default minimum command length (in characters) eligible for inline history suggestions (R5).
pub const DEFAULT_HISTORY_SUGGEST_MIN_LEN: usize = 2;

/// Minimum configurable lower bound for history suggestion length filtering (R5).
pub const MIN_HISTORY_SUGGEST_MIN_LEN: usize = 1;

/// Maximum configurable lower bound for history suggestion length filtering (R5).
pub const MAX_HISTORY_SUGGEST_MIN_LEN: usize = 64;

/// Default maximum command length (in characters) eligible for inline history suggestions (R5).
pub const DEFAULT_HISTORY_SUGGEST_MAX_LEN: usize = 256;

/// Minimum configurable upper bound for history suggestion length filtering (R5).
pub const MIN_HISTORY_SUGGEST_MAX_LEN: usize = 16;

/// Maximum configurable upper bound for history suggestion length filtering (R5).
pub const MAX_HISTORY_SUGGEST_MAX_LEN: usize = 2_048;

/// Character-length bounds for commands eligible for inline history completion (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryCompletionBounds {
    /// Minimum command length in Unicode scalar values (`chars`).
    pub min_len: usize,
    /// Maximum command length in Unicode scalar values (`chars`).
    pub max_len: usize,
}

impl Default for HistoryCompletionBounds {
    fn default() -> Self {
        Self {
            min_len: DEFAULT_HISTORY_SUGGEST_MIN_LEN,
            max_len: DEFAULT_HISTORY_SUGGEST_MAX_LEN,
        }
    }
}

impl HistoryCompletionBounds {
    /// Normalizes user-configured bounds into the supported ranges, guaranteeing
    /// `min_len <= max_len`.
    #[must_use]
    pub const fn new(min_len: usize, max_len: usize) -> Self {
        let min_len = if min_len < MIN_HISTORY_SUGGEST_MIN_LEN {
            MIN_HISTORY_SUGGEST_MIN_LEN
        } else if min_len > MAX_HISTORY_SUGGEST_MIN_LEN {
            MAX_HISTORY_SUGGEST_MIN_LEN
        } else {
            min_len
        };
        let clamped_max = if max_len < MIN_HISTORY_SUGGEST_MAX_LEN {
            MIN_HISTORY_SUGGEST_MAX_LEN
        } else if max_len > MAX_HISTORY_SUGGEST_MAX_LEN {
            MAX_HISTORY_SUGGEST_MAX_LEN
        } else {
            max_len
        };
        let max_len = if clamped_max < min_len {
            min_len
        } else {
            clamped_max
        };
        Self { min_len, max_len }
    }

    /// Whether `command` falls within `[min_len, max_len]` characters.
    #[must_use]
    pub fn allows(self, command: &str) -> bool {
        let len = command.chars().count();
        len >= self.min_len && len <= self.max_len
    }
}

/// Stable id of one command block inside a single terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CommandBlockId(u64);

impl CommandBlockId {
    /// Reserve space for additional submissions before their markers arrive.
    #[must_use]
    pub fn after(self, additional: usize) -> Self {
        Self(self.0.saturating_add(additional as u64))
    }

    /// The raw id, for labels and tests.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// What is known about how a command ended.
///
/// [`BlockStatus::Exited`] with code `0` is the only success. Running and unknown
/// are never success, including when the code was absent or not an integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockStatus {
    /// No command-end marker has arrived.
    Running,
    /// The command ended, but no usable exit code arrived with the marker.
    Unknown,
    /// The command-end marker included this exit code.
    Exited(i32),
}

impl BlockStatus {
    /// Whether the shell reported a zero exit code.
    ///
    /// Unknown and still-running commands are not success.
    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Exited(0))
    }
}

/// Which blocks a search keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockFilter {
    /// Every block.
    #[default]
    All,
    /// Still waiting for a command-end marker.
    Running,
    /// Ended without an exit code.
    Unknown,
    /// Ended with exit code 0. This is the only success filter.
    ExitedZero,
    /// Ended with a non-zero exit code.
    Failed,
}

impl BlockFilter {
    /// The next filter, in an order a single button can cycle through.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::All => Self::Running,
            Self::Running => Self::Unknown,
            Self::Unknown => Self::Failed,
            Self::Failed => Self::ExitedZero,
            Self::ExitedZero => Self::All,
        }
    }

    /// Whether a command with this status belongs to the selected filter.
    #[must_use]
    pub const fn matches(self, status: BlockStatus) -> bool {
        match self {
            Self::All => true,
            Self::Running => matches!(status, BlockStatus::Running),
            Self::Unknown => matches!(status, BlockStatus::Unknown),
            Self::ExitedZero => status.is_success(),
            Self::Failed => matches!(status, BlockStatus::Exited(code) if code != 0),
        }
    }
}

/// The lightweight list metadata of one command block (R5).
///
/// This deliberately carries neither the command nor the retained output: a panel
/// can cache it for every matched row without multiplying block text, and fetch the
/// one visible command it actually draws separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandBlockMeta {
    /// Identity of this execution.
    pub id: CommandBlockId,
    /// Exit knowledge. Never invented from a process status.
    pub status: BlockStatus,
    /// Time from output start to command end, when both markers arrived.
    pub duration: Option<Duration>,
}

/// One real command: the text the shell reported, its output, and what is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandBlock {
    /// Identity of this execution. A rerun is a different id.
    pub id: CommandBlockId,
    /// Command text taken from an `E` marker or from the grid between input and output.
    pub command: String,
    /// Bounded output tail from the grid. Only real output: an omitted prefix is
    /// reported by [`CommandBlock::output_omitted`], never by text in here.
    pub output: String,
    /// Whether the start of the output was left out to keep the block bounded, so
    /// [`CommandBlock::output`] is the retained tail and not the whole output (R2).
    pub output_omitted: bool,
    /// Exit knowledge. Never invented from a process status.
    pub status: BlockStatus,
    /// Time from output start to command end, when both markers arrived.
    pub duration: Option<Duration>,
    /// Working directory reported by the shell via OSC 7 when this command ran, if known.
    pub cwd: Option<String>,
}

/// Which part of a block goes to the clipboard (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPart {
    /// The command line only.
    Command,
    /// The retained output only. When [`CommandBlock::output_omitted`] is set this
    /// is the kept tail, not the whole output.
    Output,
    /// The command line, a newline and the retained output.
    Both,
}

impl CommandBlock {
    /// Exactly the chosen part of the block, for the clipboard.
    ///
    /// Both parts were copied off the grid (or an explicit command marker), so the
    /// text is the terminal's text, not a reconstruction from a side log. Nothing is
    /// added to mark omitted output; the caller says so from
    /// [`CommandBlock::output_omitted`]. An empty part is an empty string.
    #[must_use]
    pub fn copy_part(&self, part: CopyPart) -> String {
        match part {
            CopyPart::Command => self.command.clone(),
            CopyPart::Output => self.output.clone(),
            CopyPart::Both => match (self.command.is_empty(), self.output.is_empty()) {
                (true, true) => String::new(),
                (false, true) => self.command.clone(),
                (true, false) => self.output.clone(),
                (false, false) => format!("{}\n{}", self.command, self.output),
            },
        }
    }
}

/// Whether a block's command can be sent again, and why not (R2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RerunCheck {
    /// The command text to send. Reading it changes nothing.
    Ready(String),
    /// The command has not ended yet.
    Running,
    /// The block recorded no command text.
    Empty,
    /// The block is no longer kept: it was evicted or never existed here.
    Gone,
}

/// A point in the grid that stays put while lines scroll into history.
///
/// `stable` is `history_size + line + lines_dropped` at capture time. Converting
/// it back uses the history size at read time, so a line that moved into the
/// scrollback is still the same line until it falls out of the scrollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridAnchor {
    pub stable: i64,
    pub column: usize,
}

/// The exit field of a command-end marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitCodeField {
    /// `D` with no code.
    Missing,
    /// `D` with an integer code.
    Known(i32),
    /// `D` with a code that is not an integer. The integration can no longer be trusted.
    Unreadable,
}

/// One shell-integration event, after the OSC wrapper has been removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IntegrationEvent {
    /// `A`: the prompt, and therefore a command boundary, started.
    PromptStart,
    /// `B`: the user input started.
    InputStart,
    /// `C`: the command was submitted and output started.
    OutputStart,
    /// `D`: the command ended, with whatever exit field was present.
    CommandFinished { exit: ExitCodeField },
    /// `E`: the shell stated the command text.
    CommandText(String),
}

/// A slice of a PTY chunk: bytes the grid should parse, or a marker it should not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    /// Bytes that are not a command-block marker.
    Bytes(Vec<u8>),
    /// A complete OSC 133 / OSC 633 marker. It is not part of the grid text.
    Event(IntegrationEvent),
    /// A working directory a shell stated with OSC 7. Never part of the grid text.
    Directory(WorkingDirectory),
    /// A notification a program asked for with OSC 9 or OSC 777 (R2). Never drawn.
    Notice(ProgramNotice),
    /// A complete Sixel image (R4): the parameters before `q` and the data after it.
    /// Never given to the grid parser.
    Sixel {
        /// The `P1;P2;P3` bytes.
        params: Vec<u8>,
        /// Everything between `q` and the string terminator.
        data: Vec<u8>,
    },
    /// A Sixel image that was longer than [`MAX_SIXEL_BYTES`] and was dropped (R4).
    SixelDropped,
    /// A complete Kitty graphics command (R10): everything between `ESC _ G` and the
    /// string terminator. Never given to the grid parser.
    Kitty(Vec<u8>),
    /// A Kitty graphics command longer than [`MAX_KITTY_COMMAND_BYTES`] (R10). Only
    /// its control keys are kept, so the program can be told it was refused.
    KittyDropped {
        /// The bytes before the payload: `a=T,i=1,...`.
        control: Vec<u8>,
    },
    /// `CSI 16 t`: a program asking for the size of one cell in pixels (R10). The
    /// grid parser does not answer it.
    CellSizeQuery,
}

/// Longest Kitty graphics command, in bytes, a terminal collects (R10). Past it
/// the rest of the command is skipped up to its terminator and an error is answered.
pub const MAX_KITTY_COMMAND_BYTES: usize = 32 * 1024 * 1024;

/// Longest control part of a dropped Kitty command that is kept for the answer.
const MAX_KITTY_CONTROL: usize = 1024;

/// The cell-size query the grid parser leaves unanswered (R10).
const CELL_SIZE_QUERY: &[u8] = b"\x1b[16t";

/// Longest Sixel data, in bytes, a terminal collects for one image (R4). Past it
/// the rest of the image is skipped up to its terminator and nothing is drawn.
pub const MAX_SIXEL_BYTES: usize = 32 * 1024 * 1024;

/// What a string being collected is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Collecting {
    /// A Sixel image: `ESC P <params> q ... ESC \` (R4).
    #[default]
    Sixel,
    /// A Kitty graphics command: `ESC _ G ... ESC \` (R10).
    Kitty,
}

/// A Sixel image or a Kitty graphics command being collected across reads.
#[derive(Debug, Default)]
struct SixelCollect {
    kind: Collecting,
    params: Vec<u8>,
    data: Vec<u8>,
    /// The last byte seen was ESC: it ends the image if `\\` follows.
    pending_escape: bool,
    /// Over the limit: bytes are skipped until the terminator.
    discarding: bool,
    /// The control keys of a Kitty command that went over the limit.
    control: Vec<u8>,
}

/// How a Sixel image's data ended.
#[derive(Debug, PartialEq, Eq)]
enum SixelEnd {
    /// `ESC \\`: the image is complete; this many bytes of the input were its.
    Terminated(usize),
    /// Another escape sequence began, as a VT parser ends any device control string
    /// at an ESC: the image ends with the data so far, and the bytes from this
    /// offset on - the ESC included, `escape_before` when it came at the end of the
    /// previous read - are ordinary output again.
    Interrupted { at: usize, escape_before: bool },
    /// CAN or SUB: the image is cancelled; this many bytes were its.
    Cancelled(usize),
}

impl SixelCollect {
    /// Takes bytes until the image ends; returns how it ended, or `None` when all
    /// of `input` belonged to it.
    fn feed(&mut self, input: &[u8]) -> Option<SixelEnd> {
        let mut at = 0;
        if self.pending_escape && !input.is_empty() {
            self.pending_escape = false;
            if input[0] == b'\\' {
                return Some(SixelEnd::Terminated(1));
            }
            return Some(SixelEnd::Interrupted {
                at: 0,
                escape_before: true,
            });
        }
        while at < input.len() {
            match input[at..]
                .iter()
                .position(|byte| matches!(*byte, 0x1b | 0x18 | 0x1a))
            {
                Some(offset) => {
                    self.keep(&input[at..at + offset]);
                    let stop = at + offset;
                    if input[stop] != 0x1b {
                        return Some(SixelEnd::Cancelled(stop + 1));
                    }
                    match input.get(stop + 1) {
                        Some(b'\\') => return Some(SixelEnd::Terminated(stop + 2)),
                        Some(_) => {
                            return Some(SixelEnd::Interrupted {
                                at: stop,
                                escape_before: false,
                            });
                        }
                        None => {
                            self.pending_escape = true;
                            return None;
                        }
                    }
                }
                None => {
                    self.keep(&input[at..]);
                    at = input.len();
                }
            }
        }
        None
    }

    fn keep(&mut self, bytes: &[u8]) {
        if self.discarding || bytes.is_empty() {
            return;
        }
        let limit = match self.kind {
            Collecting::Sixel => MAX_SIXEL_BYTES,
            Collecting::Kitty => MAX_KITTY_COMMAND_BYTES,
        };
        if self.data.len() + bytes.len() > limit {
            if self.kind == Collecting::Kitty {
                let mut whole = std::mem::take(&mut self.data);
                whole.extend_from_slice(&bytes[..bytes.len().min(MAX_KITTY_CONTROL)]);
                let end = whole
                    .iter()
                    .position(|byte| *byte == b';')
                    .unwrap_or(whole.len())
                    .min(MAX_KITTY_CONTROL);
                whole.truncate(end);
                self.control = whole;
            }
            self.discarding = true;
            self.data = Vec::new();
            return;
        }
        self.data.extend_from_slice(bytes);
    }

    fn finish(self) -> Segment {
        match (self.kind, self.discarding) {
            (Collecting::Sixel, true) => Segment::SixelDropped,
            (Collecting::Sixel, false) => Segment::Sixel {
                params: self.params,
                data: self.data,
            },
            (Collecting::Kitty, true) => Segment::KittyDropped {
                control: self.control,
            },
            (Collecting::Kitty, false) => Segment::Kitty(self.data),
        }
    }

    /// What an image that another escape sequence cut short leaves: the Sixel data
    /// so far is drawn, but a Kitty command without its end is not one (R10).
    fn interrupted(self) -> Option<Segment> {
        match self.kind {
            Collecting::Sixel => Some(self.finish()),
            Collecting::Kitty => None,
        }
    }

    /// What a CAN or SUB leaves: nothing to draw.
    fn cancelled(self) -> Option<Segment> {
        match self.kind {
            Collecting::Sixel => Some(Segment::SixelDropped),
            Collecting::Kitty => None,
        }
    }
}

/// Longest notification title kept, in characters (R2).
pub const MAX_NOTICE_TITLE: usize = 256;
/// Longest notification body kept, in characters (R2).
pub const MAX_NOTICE_BODY: usize = 1024;

/// A desktop notification a program asked for (R2).
///
/// `OSC 9 ; body` (iTerm2, ConEmu, Windows Terminal) has no title; `OSC 777 ;
/// notify ; title ; body` (rxvt, foot, Ghostty) has one. Control characters are
/// dropped and both parts are cut to a fixed length, so a program cannot use a
/// notice to carry escape sequences or a flood of text into the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramNotice {
    /// The title the program gave, when it gave one.
    pub title: Option<String>,
    /// The text of the notice. Never empty.
    pub body: String,
}

impl ProgramNotice {
    /// Parses the body of an OSC 9 sequence (after `9;`).
    ///
    /// ConEmu uses `9;<number>;…` for progress, tab titles and other commands that
    /// are not notifications; those, and a body that is only digits, are not a
    /// notice and stay with the grid parser, which ignores them.
    fn parse_osc9(rest: &[u8]) -> Option<Self> {
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits > 0 && (digits == rest.len() || rest[digits] == b';') {
            return None;
        }
        let body = clean_notice_text(rest, MAX_NOTICE_BODY)?;
        Some(Self { title: None, body })
    }

    /// Parses the body of an OSC 777 sequence (after `777;`); only `notify` is a
    /// notice.
    fn parse_osc777(rest: &[u8]) -> Option<Self> {
        let rest = rest.strip_prefix(b"notify;")?;
        let (title, body) = match rest.iter().position(|byte| *byte == b';') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, &[][..]),
        };
        let title = clean_notice_text(title, MAX_NOTICE_TITLE);
        match clean_notice_text(body, MAX_NOTICE_BODY) {
            Some(body) => Some(Self { title, body }),
            // A notice with only a title still says something; it becomes the text.
            None => title.map(|body| Self { title: None, body }),
        }
    }
}

/// Decodes notice text as UTF-8 (lossily), drops control characters, trims it and
/// keeps at most `limit` characters; `None` when nothing is left.
fn clean_notice_text(raw: &[u8], limit: usize) -> Option<String> {
    let text: String = String::from_utf8_lossy(raw)
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(limit).collect())
}

/// Longest working directory a shell may report.
///
/// A path longer than this cannot be handed to a directory listing usefully, and the
/// terminal would be holding bytes on behalf of a report it cannot use, so it is
/// refused the same way a malformed one is (R15).
const MAX_DIRECTORY_PATH: usize = 4096;

/// A working directory a shell reported with OSC 7 (R15).
///
/// The value exists only when the whole report was usable: the `file` scheme, an
/// absolute path, decodable percent escapes and no control character. Anything else
/// yields no report at all, so a file view is never pointed at a path the shell did
/// not really name. Nothing here is guessed from ordinary output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkingDirectory {
    authority: String,
    path: String,
}

impl WorkingDirectory {
    /// The absolute POSIX path the shell reported.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Parses the body of an OSC 7 sequence, which is `file://<host>/<path>`.
    ///
    /// Keep the authority for local splits. SFTP still uses the path relative
    /// to its own server, whose hostname need not match the SSH alias.
    fn parse(body: &[u8]) -> Option<Self> {
        let rest = body.strip_prefix(b"file://")?;
        // A Windows shell occasionally omits the third slash (`file://C:/...`).
        if starts_with_windows_drive(rest) {
            let path = decode_path(rest)?;
            return Some(Self {
                authority: String::new(),
                path,
            });
        }
        // The authority ends at the first slash; an empty host is allowed, because a
        // shell does not always know its own name.
        let slash = rest.iter().position(|byte| *byte == b'/')?;
        let path = decode_path(&rest[slash..])?;
        let authority = std::str::from_utf8(&rest[..slash]).ok()?.to_owned();
        Some(Self { authority, path })
    }

    /// Validate a local pane's report on the launch thread, before passing it
    /// to the PTY. In particular, a nested SSH session can report a path that
    /// happens to exist on both machines.
    #[must_use]
    pub fn local_start_directory(&self) -> Option<&std::path::Path> {
        let path = std::path::Path::new(&self.path);
        if !path.is_absolute() || self.path.starts_with("//") || self.path.starts_with(r"\\") {
            return None;
        }
        if !self.authority.is_empty() && !self.authority.eq_ignore_ascii_case("localhost") {
            let host = local_host_name()?;
            let short = host.split('.').next()?;
            if !self.authority.eq_ignore_ascii_case(&host)
                && !self.authority.eq_ignore_ascii_case(short)
            {
                return None;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: name is a live NUL-terminated path; access only reads it.
            if unsafe { libc::access(name.as_ptr(), libc::X_OK | libc::R_OK) } != 0 {
                return None;
            }
        }
        path.is_dir().then_some(path)
    }
}

#[cfg(unix)]
fn local_host_name() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: the whole buffer is writable. Reject an unterminated name.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name.iter().position(|&c| c == 0)?;
    std::str::from_utf8(&name[..end]).ok().map(str::to_owned)
}

#[cfg(not(unix))]
fn local_host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

fn starts_with_windows_drive(bytes: &[u8]) -> bool {
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// Normalizes `/C:/...`, `/C:`, `/C:\...`, or `C:/...` into a clean Windows drive
/// path (`C:/...`), returning `None` when the text is not a Windows drive path.
fn normalize_windows_drive(text: &str) -> Option<String> {
    let stripped = text.strip_prefix('/').unwrap_or(text);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 {
            return Some(format!("{stripped}/"));
        }
        if matches!(bytes[2], b'/' | b'\\') {
            return Some(stripped.replace('\\', "/"));
        }
    }
    None
}

/// Percent-decodes one path and refuses it unless it is an absolute POSIX or
/// Windows drive path of visible characters.
fn decode_path(raw: &[u8]) -> Option<String> {
    if raw.len() > MAX_DIRECTORY_PATH {
        return None;
    }
    let mut decoded = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%' {
            let high = hex_digit(*raw.get(index + 1)?)?;
            let low = hex_digit(*raw.get(index + 2)?)?;
            decoded.push(high * 16 + low);
            index += 3;
        } else {
            decoded.push(raw[index]);
            index += 1;
        }
    }
    let text = String::from_utf8(decoded).ok()?;
    let path = if let Some(windows) = normalize_windows_drive(&text) {
        windows
    } else if text.starts_with('/') {
        text
    } else {
        // A relative path is not a directory: it says nothing about where the shell is.
        return None;
    };
    if path.len() > MAX_DIRECTORY_PATH {
        return None;
    }
    // A path with a control character cannot be shown or requested as one name, and a
    // percent-encoded NUL lands here too.
    if path
        .chars()
        .any(|character| (character as u32) < 0x20 || character == '\u{7f}')
    {
        return None;
    }
    Some(path)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Splits a byte stream so command markers can be handled beside the grid parser.
///
/// An incomplete OSC at the end of a chunk is held until the terminator arrives,
/// so a marker cut between two reads is still one marker. An OSC 7 becomes a
/// directory report; any other sequence, including OSC 0 and OSC 52, is returned
/// unchanged for the grid parser.
#[derive(Debug, Default)]
pub(crate) struct IntegrationSplitter {
    held: Vec<u8>,
    /// A Sixel image whose terminator has not arrived yet (R4).
    sixel: Option<SixelCollect>,
}

impl IntegrationSplitter {
    pub(crate) fn new() -> Self {
        Self {
            held: Vec::new(),
            sixel: None,
        }
    }

    /// Only OSC, DCS, APC and the cell-size query need splitting. Keep a trailing
    /// escape until we know its introducer, and a trailing start of the query until
    /// we know it is one.
    pub(crate) fn can_pass_through(&self, input: &[u8]) -> bool {
        if !self.held.is_empty() || self.sixel.is_some() {
            return false;
        }
        let mut rest = input;
        while let Some(at) = rest.iter().position(|byte| *byte == 0x1b) {
            let sequence = &rest[at..];
            match sequence.get(1) {
                None | Some(b']' | b'P' | b'_') => return false,
                Some(b'[') => {
                    // The query itself, or what may be its start at the end of the
                    // chunk. Every other CSI goes straight to the grid parser.
                    let known = sequence.len().min(CELL_SIZE_QUERY.len());
                    if sequence[..known] == CELL_SIZE_QUERY[..known] {
                        return false;
                    }
                }
                Some(_) => {}
            }
            rest = &rest[at + 1..];
        }
        true
    }

    /// Appends `input` and returns every complete segment it now contains.
    pub(crate) fn push(&mut self, input: &[u8]) -> Vec<Segment> {
        let mut out = Vec::new();
        let mut rest: Vec<u8> = input.to_vec();
        loop {
            if let Some(collect) = self.sixel.as_mut() {
                let Some(end) = collect.feed(&rest) else {
                    return out;
                };
                let Some(done) = self.sixel.take() else {
                    return out;
                };
                match end {
                    SixelEnd::Terminated(used) => {
                        out.push(done.finish());
                        rest.drain(..used);
                    }
                    // Whatever was drawn before the interruption is the image; the
                    // rest is output the terminal must show (R4).
                    SixelEnd::Interrupted { at, escape_before } => {
                        out.extend(done.interrupted());
                        rest.drain(..at);
                        if escape_before {
                            rest.insert(0, 0x1b);
                        }
                    }
                    SixelEnd::Cancelled(used) => {
                        out.extend(done.cancelled());
                        rest.drain(..used);
                    }
                }
            }
            match self.push_plain(&rest, &mut out) {
                Some(after) => rest = after,
                None => return out,
            }
        }
    }

    /// The splitting of everything but Sixel data. Returns the bytes that follow a
    /// Sixel introducer, which then belong to the image, when one started.
    fn push_plain(&mut self, input: &[u8], out: &mut Vec<Segment>) -> Option<Vec<u8>> {
        self.held.extend_from_slice(input);
        let mut plain = Vec::new();
        let mut consumed = 0;
        let mut started = None;
        loop {
            match take_one(&self.held[consumed..]) {
                Take::NeedMore => break,
                Take::Plain(0) => break,
                Take::Plain(n) => {
                    let n = n.min(self.held.len() - consumed);
                    plain.extend_from_slice(&self.held[consumed..consumed + n]);
                    consumed += n;
                }
                Take::Event(n, event) => {
                    if !plain.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut plain)));
                    }
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    out.push(Segment::Event(event));
                }
                Take::Directory(n, directory) => {
                    if !plain.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut plain)));
                    }
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    out.push(Segment::Directory(directory));
                }
                Take::Notice(n, notice) => {
                    if !plain.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut plain)));
                    }
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    out.push(Segment::Notice(notice));
                }
                Take::SixelStart(n, params) => {
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    self.sixel = Some(SixelCollect {
                        params,
                        ..SixelCollect::default()
                    });
                    started = Some(self.held[consumed..].to_vec());
                    consumed = self.held.len();
                    break;
                }
                Take::KittyStart(n) => {
                    if !plain.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut plain)));
                    }
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    self.sixel = Some(SixelCollect {
                        kind: Collecting::Kitty,
                        ..SixelCollect::default()
                    });
                    started = Some(self.held[consumed..].to_vec());
                    consumed = self.held.len();
                    break;
                }
                Take::CellSizeQuery(n) => {
                    if !plain.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut plain)));
                    }
                    let n = n.min(self.held.len() - consumed);
                    consumed += n;
                    out.push(Segment::CellSizeQuery);
                }
            }
        }
        self.held.drain(..consumed);
        if !plain.is_empty() {
            out.push(Segment::Bytes(plain));
        }
        started
    }
}

enum Take {
    NeedMore,
    Plain(usize),
    Event(usize, IntegrationEvent),
    Directory(usize, WorkingDirectory),
    Notice(usize, ProgramNotice),
    /// `ESC P <params> q`: a Sixel image starts after this many bytes (R4).
    SixelStart(usize, Vec<u8>),
    /// `ESC _ G`: a Kitty graphics command starts after this many bytes (R10).
    KittyStart(usize),
    /// `CSI 16 t`, this many bytes long (R10).
    CellSizeQuery(usize),
}

/// Longest `P1;P2;P3` run accepted before a Sixel `q`.
const MAX_DCS_PARAMS: usize = 64;

/// How long an unfinished OSC may be held before it is treated as ordinary text.
///
/// A program that emits ESC `]` and then a long run of normal output must not
/// stall the grid waiting for a terminator that is not coming.
const MAX_HELD_OSC: usize = 8192;

fn take_one(data: &[u8]) -> Take {
    if data.is_empty() {
        return Take::NeedMore;
    }
    let Some(esc) = data.iter().position(|byte| *byte == 0x1b) else {
        return Take::Plain(data.len());
    };
    if esc > 0 {
        return Take::Plain(esc);
    }
    if data.len() == 1 {
        return Take::NeedMore;
    }
    if data[1] == b'P' {
        // DCS. Only Sixel (`ESC P <digits and ;> q`) is taken out; any other
        // device control string goes on to the grid parser, which handles or
        // ignores it as before (R4).
        let params = data[2..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b';')
            .count();
        if params > MAX_DCS_PARAMS {
            return Take::Plain(1);
        }
        return match data.get(2 + params) {
            None => Take::NeedMore,
            Some(b'q') => Take::SixelStart(3 + params, data[2..2 + params].to_vec()),
            Some(_) => Take::Plain(1),
        };
    }
    if data[1] == b'_' {
        // APC. Only a Kitty graphics command (`ESC _ G`) is taken out; any other
        // application program command goes on to the grid parser as before (R10).
        return match data.get(2) {
            None => Take::NeedMore,
            Some(b'G') => Take::KittyStart(3),
            Some(_) => Take::Plain(1),
        };
    }
    if data[1] == b'[' {
        // Only the cell-size query is answered here; the grid parser does not
        // know it (R10). Every other CSI is ordinary output.
        let known = data.len().min(CELL_SIZE_QUERY.len());
        if data[..known] != CELL_SIZE_QUERY[..known] {
            return Take::Plain(1);
        }
        if known < CELL_SIZE_QUERY.len() {
            return Take::NeedMore;
        }
        return Take::CellSizeQuery(CELL_SIZE_QUERY.len());
    }
    if data[1] != b']' {
        return Take::Plain(1);
    }
    let mut index = 2;
    while index < data.len() {
        if data[index] == 0x07 {
            return classify(&data[2..index], index + 1);
        }
        if data[index] == 0x1b {
            if index + 1 >= data.len() {
                return if data.len() > MAX_HELD_OSC {
                    Take::Plain(1)
                } else {
                    Take::NeedMore
                };
            }
            if data[index + 1] == b'\\' {
                return classify(&data[2..index], index + 2);
            }
        }
        index += 1;
        if index > MAX_HELD_OSC {
            return Take::Plain(1);
        }
    }
    if data.len() > MAX_HELD_OSC {
        Take::Plain(1)
    } else {
        Take::NeedMore
    }
}

fn classify(body: &[u8], end: usize) -> Take {
    let Some(separator) = body.iter().position(|byte| *byte == b';') else {
        return Take::Plain(end);
    };
    let rest = &body[separator + 1..];
    match &body[..separator] {
        // OSC 7 is the shell stating its working directory. It is not a command block
        // and it is never drawn: the file view may follow it (R15). A report that
        // cannot be used is not turned into a different path.
        b"7" => {
            return match WorkingDirectory::parse(rest) {
                Some(directory) => Take::Directory(end, directory),
                None => Take::Plain(end),
            };
        }
        // A program asking for a desktop notification (R2). It is never drawn; an
        // OSC 9 that is a ConEmu command, or a 777 that is not `notify`, goes on to
        // the grid parser, which ignores it as before.
        b"9" => {
            return match ProgramNotice::parse_osc9(rest) {
                Some(notice) => Take::Notice(end, notice),
                None => Take::Plain(end),
            };
        }
        b"777" => {
            return match ProgramNotice::parse_osc777(rest) {
                Some(notice) => Take::Notice(end, notice),
                None => Take::Plain(end),
            };
        }
        // OSC 0 and OSC 52 keep going to the grid, which already handles them.
        b"133" | b"633" => {}
        _ => return Take::Plain(end),
    }
    let code = if &body[..separator] == b"133" {
        "133"
    } else {
        "633"
    };
    match parse_marker(code, &String::from_utf8_lossy(rest)) {
        Some(event) => Take::Event(end, event),
        None => Take::Plain(end),
    }
}

fn parse_marker(code: &str, rest: &str) -> Option<IntegrationEvent> {
    let (kind, arg) = rest.split_once(';').unwrap_or((rest, ""));
    let kind = kind.chars().next()?;
    match kind {
        'A' => Some(IntegrationEvent::PromptStart),
        'B' => Some(IntegrationEvent::InputStart),
        'C' => Some(IntegrationEvent::OutputStart),
        'D' => Some(IntegrationEvent::CommandFinished {
            exit: parse_exit(arg),
        }),
        'E' => {
            let raw = if code == "633" {
                arg.split(';').next().unwrap_or("")
            } else {
                arg
            };
            Some(IntegrationEvent::CommandText(unescape_command(raw)))
        }
        _ => None,
    }
}

fn parse_exit(arg: &str) -> ExitCodeField {
    let field = arg.split(';').next().unwrap_or("").trim();
    if field.is_empty() {
        ExitCodeField::Missing
    } else if let Ok(code) = field.parse::<i32>() {
        ExitCodeField::Known(code)
    } else {
        ExitCodeField::Unreadable
    }
}

/// VS Code's OSC 633 escapes a semicolon in the command as `\x3b`.
fn unescape_command(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.peek().copied() {
            Some('\\') => {
                chars.next();
                out.push('\\');
            }
            Some('x' | 'X') => {
                chars.next();
                let high = chars.next();
                let low = chars.next();
                match (high, low) {
                    (Some(high), Some(low)) => {
                        let hex = format!("{high}{low}");
                        match u8::from_str_radix(&hex, 16) {
                            Ok(byte) => out.push(char::from(byte)),
                            Err(_) => {
                                out.push('\\');
                                out.push('x');
                                out.push(high);
                                out.push(low);
                            }
                        }
                    }
                    _ => out.push('\\'),
                }
            }
            _ => out.push('\\'),
        }
    }
    out
}

fn tidy_command(text: &str) -> String {
    text.trim_matches(['\n', '\r']).trim().to_owned()
}

pub(crate) const MAX_BLOCK_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_FINISHED_BLOCK_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_FINISHED_BLOCKS: usize = 1000;

/// Output read off the grid for one block, before it is bounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutputTail {
    /// The text that was read.
    pub text: String,
    /// Whether earlier output was already left out while reading it.
    pub omitted: bool,
}

/// Trims the output and keeps at most [`MAX_BLOCK_OUTPUT_BYTES`] of its end.
///
/// Returns the kept text and whether anything before it was left out, either here
/// or while the grid was read.
fn tidy_output(tail: &OutputTail) -> (String, bool) {
    let text = tail.text.trim_matches(['\n', '\r']).trim_end();
    if text.len() <= MAX_BLOCK_OUTPUT_BYTES {
        return (text.to_owned(), tail.omitted);
    }
    let mut start = text.len() - MAX_BLOCK_OUTPUT_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Prompt,
    Input,
    Output,
}

#[derive(Debug, Default)]
struct RunningOutput {
    text: String,
    omitted: bool,
}

#[derive(Debug)]
struct OpenBlock {
    id: CommandBlockId,
    explicit: Option<String>,
    command: String,
    output: Mutex<RunningOutput>,
    input_at: Option<GridAnchor>,
    output_at: Option<GridAnchor>,
    phase: Phase,
    started: Option<Instant>,
    cwd: Option<String>,
}

impl OpenBlock {
    fn prompt(id: CommandBlockId, cwd: Option<String>) -> Self {
        Self {
            id,
            explicit: None,
            command: String::new(),
            output: Mutex::new(RunningOutput::default()),
            input_at: None,
            output_at: None,
            phase: Phase::Prompt,
            started: None,
            cwd,
        }
    }

    fn snapshot(&self) -> CommandBlock {
        let output = self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CommandBlock {
            id: self.id,
            command: self.command.clone(),
            output: output.text.clone(),
            output_omitted: output.omitted,
            status: BlockStatus::Running,
            duration: None,
            cwd: self.cwd.clone(),
        }
    }

    fn close(self, status: BlockStatus, duration: Option<Duration>) -> CommandBlock {
        let output = self
            .output
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CommandBlock {
            id: self.id,
            command: self.command,
            output: output.text,
            output_omitted: output.omitted,
            status,
            duration,
            cwd: self.cwd,
        }
    }
}

/// Blocks accumulated from markers. The grid itself is not stored here.
#[derive(Debug, Default)]
pub(crate) struct BlockBook {
    finished: Vec<CommandBlock>,
    // Kept separately from the copyable command/output snapshot. A stable
    // position is meaningful only in the terminal that owns the block.
    positions: HashMap<CommandBlockId, GridAnchor>,
    finished_bytes: usize,
    open: Option<OpenBlock>,
    next_id: u64,
    seen: bool,
    failed: bool,
    /// Changes whenever a block is added, changed or evicted (R5).
    generation: AtomicU64,
}

impl BlockBook {
    pub(crate) fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    /// An empty book that follows this one: ids and the generation keep counting,
    /// so an id or a cached list from before the clear never names a new block.
    pub(crate) fn cleared(&self) -> Self {
        Self {
            next_id: self.next_id,
            generation: AtomicU64::new(self.generation().wrapping_add(1)),
            ..Self::default()
        }
    }

    /// A number that differs after every block add, update or eviction.
    ///
    /// Equal numbers mean the same blocks with the same text and status, so a list
    /// built from [`BlockBook::search_ids`] can be reused while it stays the same.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// Forgets a previous integration failure so an explicit retry can listen again.
    ///
    /// Block text and the grid are left as they are.
    pub(crate) fn clear_failure(&mut self) {
        if self.failed {
            self.failed = false;
            self.changed();
        }
    }

    /// Marks the integration unusable and closes a running command as unknown.
    ///
    /// No block is rewritten into a success, and this method has no grid to clear.
    pub(crate) fn fail(&mut self) {
        self.failed = true;
        self.changed();
        self.close_open(BlockStatus::Unknown, None);
    }

    pub(crate) fn has_blocks(&self) -> bool {
        !self.finished.is_empty()
            || self
                .open
                .as_ref()
                .is_some_and(|open| open.phase != Phase::Prompt)
    }

    pub(crate) fn input_anchor(&self) -> Option<GridAnchor> {
        self.open.as_ref().and_then(|open| open.input_at)
    }

    /// The latest executed command within `bounds` with a printable continuation.
    /// Control bytes in a shell-reported command must never become input through
    /// completion.
    pub(crate) fn history_suffix(
        &self,
        prefix: &str,
        bounds: HistoryCompletionBounds,
    ) -> Option<&str> {
        self.finished.iter().rev().find_map(|block| {
            if block.duration.is_none() && !matches!(block.status, BlockStatus::Exited(_)) {
                return None;
            }
            if !bounds.allows(&block.command) {
                return None;
            }
            let suffix = block.command.strip_prefix(prefix)?;
            // A blank hint would silently intercept Right and Escape. Keep
            // whitespace in a visible suggestion exactly as the shell sent it.
            (!suffix.trim().is_empty() && !suffix.chars().any(char::is_control)).then_some(suffix)
        })
    }

    pub(crate) fn open_command(&self) -> Option<&str> {
        self.open.as_ref().map(|open| open.command.as_str())
    }

    pub(crate) fn output_anchor(&self) -> Option<GridAnchor> {
        self.open.as_ref().and_then(|open| open.output_at)
    }

    pub(crate) fn command_anchor(&self, id: CommandBlockId) -> Option<GridAnchor> {
        self.positions.get(&id).copied().or_else(|| {
            self.listed_open()
                .filter(|open| open.id == id)
                .and_then(|open| open.input_at.or(open.output_at))
        })
    }

    /// Move both running and finished command marks when a resize reflows rows.
    pub(crate) fn remap_anchors(&mut self, map: impl Fn(i64, usize) -> (i64, usize)) {
        for anchor in self.positions.values_mut() {
            (anchor.stable, anchor.column) = map(anchor.stable, anchor.column);
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        for anchor in [&mut open.input_at, &mut open.output_at]
            .into_iter()
            .flatten()
        {
            (anchor.stable, anchor.column) = map(anchor.stable, anchor.column);
        }
    }

    pub(crate) fn in_input(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.phase == Phase::Input)
    }

    pub(crate) fn in_output(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.phase == Phase::Output)
    }

    pub(crate) fn is_open_id(&self, id: CommandBlockId) -> bool {
        self.listed_open().is_some_and(|open| open.id == id)
    }

    pub(crate) fn set_running_output_shared(&self, tail: Option<OutputTail>) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        if open.phase != Phase::Output {
            return;
        }
        if let Some(tail) = tail {
            let (text, omitted) = tidy_output(&tail);
            let mut current = open
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if text != current.text || omitted != current.omitted {
                current.text = text;
                current.omitted = omitted;
                drop(current);
                self.changed();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_running_output(&mut self, tail: Option<OutputTail>) {
        self.set_running_output_shared(tail);
    }

    pub(crate) fn set_scraped_command(&mut self, text: Option<String>) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.explicit.is_some() {
            return;
        }
        if let Some(text) = text {
            let command = tidy_command(&text);
            if command != open.command {
                open.command = command;
                self.changed();
            }
        }
    }

    /// Records an OSC 7 working directory report on the current open block.
    ///
    /// While the block is in the prompt or input phase, newer OSC 7 reports update
    /// `cwd` because many shells emit OSC 7 after `133;A`. Once command output has
    /// started, an already captured `cwd` is preserved as the directory where the
    /// command began, while an absent `cwd` is filled in if the shell reports one.
    pub(crate) fn set_directory(&mut self, cwd: &str) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let should_update = open.phase != Phase::Output || open.cwd.is_none();
        if should_update && open.cwd.as_deref() != Some(cwd) {
            open.cwd = Some(cwd.to_owned());
            if open.phase != Phase::Prompt {
                self.changed();
            }
        }
    }

    pub(crate) fn prompt_start(&mut self, cwd: Option<&str>) {
        self.seen = true;
        let previous = self.open.take();
        // A prompt drawn again before anything was typed - a second integration
        // reporting the same prompt, or a prompt redrawn in place - is the same
        // prompt, not a command (R1).
        if let Some(previous) = previous
            && previous.phase != Phase::Prompt
            && !(previous.phase == Phase::Input && previous.command.is_empty())
        {
            // A new prompt without a command-end marker is not a successful command.
            self.record_open(previous, BlockStatus::Unknown, None);
        }
        self.open = Some(OpenBlock::prompt(self.allocate(), cwd.map(str::to_owned)));
        self.changed();
    }

    pub(crate) fn input_start(&mut self, anchor: GridAnchor, cwd: Option<&str>) {
        self.seen = true;
        let open = self.ensure_open(cwd);
        if let Some(cwd) = cwd {
            open.cwd = Some(cwd.to_owned());
        }
        open.phase = Phase::Input;
        open.input_at = Some(anchor);
        self.changed();
    }

    pub(crate) fn set_explicit_command(&mut self, command: String, cwd: Option<&str>) {
        self.seen = true;
        let open = self.ensure_open(cwd);
        if open.cwd.is_none() {
            open.cwd = cwd.map(str::to_owned);
        }
        let command = tidy_command(&command);
        open.explicit = Some(command.clone());
        open.command = command;
        self.changed();
    }

    pub(crate) fn output_start(
        &mut self,
        scraped: Option<String>,
        anchor: GridAnchor,
        now: Instant,
        cwd: Option<&str>,
    ) {
        self.seen = true;
        let open = self.ensure_open(cwd);
        if let Some(cwd) = cwd {
            open.cwd = Some(cwd.to_owned());
        }
        if let Some(explicit) = open.explicit.clone() {
            open.command = explicit;
        } else if let Some(scraped) = scraped {
            open.command = tidy_command(&scraped);
        }
        open.output_at = Some(anchor);
        {
            let mut output = open
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            output.text.clear();
            output.omitted = false;
        }
        open.phase = Phase::Output;
        open.started = Some(now);
        self.changed();
    }

    /// Closes the running block because the shell reported a command end.
    ///
    /// Returns whether a command was really ended. An end marker that arrives while
    /// no command had started - at a prompt, or with no block open at all - records
    /// nothing that could be called a finished command, so a caller that marks a
    /// background tab is not told a command ended when none ran (R7).
    pub(crate) fn finish(
        &mut self,
        output: Option<OutputTail>,
        exit: ExitCodeField,
        now: Instant,
        cwd: Option<&str>,
    ) -> bool {
        self.seen = true;
        if matches!(exit, ExitCodeField::Unreadable) {
            self.failed = true;
            self.changed();
        }
        let Some(mut open) = self.open.take() else {
            // An end marker with no command does not invent a successful block.
            return false;
        };
        // A block that never left the prompt has no command to report as ended, and
        // nothing to record either: a second integration repeating the end marker
        // after the new prompt began must leave that prompt open (R1).
        if open.phase == Phase::Prompt && open.command.is_empty() {
            self.open = Some(open);
            return false;
        }
        self.changed();
        if open.cwd.is_none() {
            open.cwd = cwd.map(str::to_owned);
        }
        if let Some(output) = output {
            let (text, omitted) = tidy_output(&output);
            let mut current = open
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            current.text = text;
            current.omitted = omitted;
        }
        let duration = open
            .started
            .map(|started| now.saturating_duration_since(started));
        let status = match exit {
            ExitCodeField::Missing | ExitCodeField::Unreadable => BlockStatus::Unknown,
            ExitCodeField::Known(code) => BlockStatus::Exited(code),
        };
        self.record_open(open, status, duration);
        true
    }

    /// The current prompt may already have an ID, even before the shell
    /// echoes input. A running command or a line already sent cannot be reused.
    pub(crate) fn submission_id(
        &self,
        input_sent: bool,
        previous: Option<CommandBlockId>,
    ) -> CommandBlockId {
        let candidate = self
            .open
            .as_ref()
            .filter(|open| {
                open.command.is_empty()
                    && (open.phase == Phase::Prompt || (open.phase == Phase::Input && !input_sent))
            })
            .map_or(self.next_id, |open| open.id.get());
        let unclaimed = previous.map_or(1, |id| id.get().saturating_add(1));
        CommandBlockId(candidate.max(unclaimed))
    }

    /// The block that ended most recently, if any is still kept.
    pub(crate) fn last_finished(&self) -> Option<&CommandBlock> {
        self.finished.last()
    }

    /// Returns the full count and the requested tail in chronological order.
    /// Finished blocks can be borrowed directly. Only the running block needs a snapshot.
    pub(crate) fn recent(
        &self,
        limit: usize,
    ) -> (
        usize,
        impl DoubleEndedIterator<Item = Cow<'_, CommandBlock>>,
    ) {
        let open = self.listed_open();
        let total = self.finished.len() + usize::from(open.is_some());
        let skip = total.saturating_sub(limit).min(self.finished.len());
        let finished = self.finished[skip..].iter().map(Cow::Borrowed);
        let running = open
            .filter(|_| limit > 0)
            .into_iter()
            .map(|block| Cow::Owned(block.snapshot()));
        (total, finished.chain(running))
    }

    /// Blocks whose command or output matches a query, limited by `filter`.
    ///
    /// The comparison is the scrollback's own ([`crate::core::SearchOptions`]), so
    /// case and expressions mean the same thing in both places. An empty query keeps
    /// every block the filter allows; an unusable expression is an error, never an
    /// empty list.
    pub(crate) fn search(
        &self,
        query: &str,
        filter: BlockFilter,
        options: SearchOptions,
    ) -> Result<Vec<CommandBlock>, SearchFailure> {
        let matches = Self::matching(query, filter, options)?;
        let mut found: Vec<_> = self
            .finished
            .iter()
            .filter(|block| matches(block.status, &block.command, &block.output))
            .cloned()
            .collect();
        if let Some(open) = self.listed_open() {
            let output = open
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches(BlockStatus::Running, &open.command, &output.text) {
                found.push(CommandBlock {
                    id: open.id,
                    command: open.command.clone(),
                    output: output.text.clone(),
                    output_omitted: output.omitted,
                    status: BlockStatus::Running,
                    duration: None,
                    cwd: open.cwd.clone(),
                });
            }
        }
        Ok(found)
    }

    /// Ids of the blocks [`BlockBook::search`] would return, in the same order
    /// (oldest first, the running block last), without copying any block (R5).
    pub(crate) fn search_ids(
        &self,
        query: &str,
        filter: BlockFilter,
        options: SearchOptions,
    ) -> Result<Vec<CommandBlockId>, SearchFailure> {
        let matches = Self::matching(query, filter, options)?;
        let mut found: Vec<_> = self
            .finished
            .iter()
            .filter(|block| matches(block.status, &block.command, &block.output))
            .map(|block| block.id)
            .collect();
        if let Some(open) = self.listed_open() {
            let output = open
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches(BlockStatus::Running, &open.command, &output.text) {
                found.push(open.id);
            }
        }
        Ok(found)
    }

    /// The one test both searches apply: the filter, then the query against the
    /// command or the retained output.
    fn matching(
        query: &str,
        filter: BlockFilter,
        options: SearchOptions,
    ) -> Result<impl Fn(BlockStatus, &str, &str) -> bool, SearchFailure> {
        let matcher = if query.is_empty() {
            None
        } else {
            Some(Matcher::compile(query, options)?)
        };
        Ok(move |status: BlockStatus, command: &str, output: &str| {
            filter.matches(status)
                && matcher
                    .as_ref()
                    .is_none_or(|matcher| matcher.is_match(command) || matcher.is_match(output))
        })
    }

    /// The open block, once a command has actually started.
    fn listed_open(&self) -> Option<&OpenBlock> {
        self.open
            .as_ref()
            .filter(|open| open.phase != Phase::Prompt)
    }

    /// A finished block by id, without copying it.
    pub(crate) fn finished_block(&self, id: CommandBlockId) -> Option<&CommandBlock> {
        // Ids are allocated in order and blocks finish in that order.
        self.finished
            .binary_search_by_key(&id.0, |block| block.id.0)
            .ok()
            .map(|index| &self.finished[index])
    }

    pub(crate) fn get(&self, id: CommandBlockId) -> Option<CommandBlock> {
        self.finished_block(id).cloned().or_else(|| {
            self.listed_open()
                .filter(|open| open.id == id)
                .map(OpenBlock::snapshot)
        })
    }

    /// List metadata of one block without copying its command or output (R5).
    pub(crate) fn meta(&self, id: CommandBlockId) -> Option<CommandBlockMeta> {
        if let Some(block) = self.finished_block(id) {
            return Some(CommandBlockMeta {
                id: block.id,
                status: block.status,
                duration: block.duration,
            });
        }
        self.listed_open()
            .filter(|open| open.id == id)
            .map(|open| CommandBlockMeta {
                id: open.id,
                status: BlockStatus::Running,
                duration: None,
            })
    }

    /// The command text of one block, without touching its retained output (R5).
    ///
    /// Rows call this only when they are visible; the whole block remains the read
    /// for the open details and the clipboard, where the output is actually needed.
    pub(crate) fn command(&self, id: CommandBlockId) -> Option<String> {
        if let Some(block) = self.finished_block(id) {
            return Some(block.command.clone());
        }
        self.listed_open()
            .filter(|open| open.id == id)
            .map(|open| open.command.clone())
    }

    /// Whether the block's command can be sent again, and why not (R2).
    pub(crate) fn rerun_check(&self, id: CommandBlockId) -> RerunCheck {
        if let Some(block) = self.finished_block(id) {
            return if block.command.trim().is_empty() {
                RerunCheck::Empty
            } else {
                RerunCheck::Ready(block.command.clone())
            };
        }
        if self.listed_open().is_some_and(|open| open.id == id) {
            return RerunCheck::Running;
        }
        RerunCheck::Gone
    }

    fn record_open(&mut self, open: OpenBlock, status: BlockStatus, duration: Option<Duration>) {
        if let Some(anchor) = open.input_at.or(open.output_at) {
            self.positions.insert(open.id, anchor);
        }
        self.record(open.close(status, duration));
    }

    fn record(&mut self, block: CommandBlock) {
        self.changed();
        self.finished_bytes +=
            block.command.len() + block.output.len() + block.cwd.as_ref().map_or(0, String::len);
        self.finished.push(block);
        let mut remove = 0;
        while self.finished.len() - remove > MAX_FINISHED_BLOCKS
            || self.finished_bytes > MAX_FINISHED_BLOCK_BYTES
        {
            let old = &self.finished[remove];
            self.positions.remove(&old.id);
            self.finished_bytes -=
                old.command.len() + old.output.len() + old.cwd.as_ref().map_or(0, String::len);
            remove += 1;
        }
        if remove > 0 {
            self.finished.drain(..remove);
        }
    }

    fn close_open(&mut self, status: BlockStatus, duration: Option<Duration>) {
        let Some(open) = self.open.take() else {
            return;
        };
        if open.phase == Phase::Prompt && open.command.is_empty() {
            return;
        }
        self.record_open(open, status, duration);
    }

    fn ensure_open(&mut self, cwd: Option<&str>) -> &mut OpenBlock {
        if self.open.is_none() {
            let id = self.allocate();
            self.open = Some(OpenBlock::prompt(id, cwd.map(str::to_owned)));
        }
        self.open
            .as_mut()
            .expect("the open block was just inserted")
    }

    fn allocate(&mut self) -> CommandBlockId {
        let id = CommandBlockId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_change_passes_through_but_a_split_osc_waits_for_its_terminator() {
        let mut splitter = IntegrationSplitter::new();
        assert!(splitter.can_pass_through(b"\x1b[31m[warn]\x1b[0m"));
        assert!(!splitter.can_pass_through(b"end\x1b"));
        splitter.push(b"end\x1b");
        assert!(!splitter.can_pass_through(b"]7;file:///tmp"));
        assert!(splitter.push(b"]7;file:///tmp").is_empty());
        assert!(!splitter.can_pass_through(b"\x07"));
        assert!(matches!(
            &splitter.push(b"\x07")[..],
            [Segment::Directory(_)]
        ));
        assert!(splitter.can_pass_through(b"\x1b[2J"));
    }

    #[test]
    fn block_retention_is_bounded_and_keeps_newest_commands() {
        let mut book = BlockBook::new();
        for id in 0..1200 {
            book.record(CommandBlock {
                id: CommandBlockId(id),
                command: format!("command {id}"),
                output: "x".repeat(16 * 1024),
                output_omitted: false,
                status: BlockStatus::Exited(0),
                duration: None,
                cwd: None,
            });
        }
        assert!(book.finished.len() <= MAX_FINISHED_BLOCKS);
        assert!(book.finished_bytes <= MAX_FINISHED_BLOCK_BYTES);
        assert_eq!(book.finished.last().unwrap().command, "command 1199");
        assert!(book.get(CommandBlockId(0)).is_none());
        let long = "中文".repeat(MAX_BLOCK_OUTPUT_BYTES);
        let (text, omitted) = tidy_output(&OutputTail {
            text: long.clone(),
            omitted: false,
        });
        assert!(omitted, "a cut output says so in the flag");
        assert!(text.len() <= MAX_BLOCK_OUTPUT_BYTES);
        assert!(
            !text.contains('…'),
            "no marker text is mixed into the output"
        );
        assert!(text.ends_with("中文"));
        assert!(long.ends_with(&text), "the retained part is the real tail");
        assert!(MAX_BLOCK_OUTPUT_BYTES - text.len() < "中".len());

        let (text, omitted) = tidy_output(&OutputTail {
            text: "\nshort\n".to_owned(),
            omitted: false,
        });
        assert_eq!((text.as_str(), omitted), ("short", false));
        let (text, omitted) = tidy_output(&OutputTail {
            text: "kept tail".to_owned(),
            omitted: true,
        });
        assert_eq!(
            (text.as_str(), omitted),
            ("kept tail", true),
            "a prefix left out while reading the grid stays reported"
        );
    }

    const ANCHOR: GridAnchor = GridAnchor {
        stable: 0,
        column: 0,
    };

    /// Opens a new block whose command `command` has started running.
    fn start(book: &mut BlockBook, command: &str) {
        book.prompt_start(None);
        book.input_start(ANCHOR, None);
        if !command.is_empty() {
            book.set_explicit_command(command.to_owned(), None);
        }
        book.output_start(None, ANCHOR, Instant::now(), None);
    }

    fn finish_with(book: &mut BlockBook, output: &str, code: i32) {
        book.finish(
            Some(OutputTail {
                text: output.to_owned(),
                omitted: false,
            }),
            ExitCodeField::Known(code),
            Instant::now(),
            None,
        );
    }

    /// One whole command, from prompt to end marker.
    fn run(book: &mut BlockBook, command: &str, output: &str, code: i32) {
        start(book, command);
        finish_with(book, output, code);
    }

    #[test]
    fn history_completion_skips_blank_suffixes_and_preserves_visible_text() {
        let mut book = BlockBook::new();
        // Exercise the suggestion filter independently of command capture,
        // which currently trims trailing whitespace before recording.
        let record = |book: &mut BlockBook, command: &str| {
            book.record(CommandBlock {
                id: CommandBlockId(book.finished.len() as u64),
                command: command.to_owned(),
                output: String::new(),
                output_omitted: false,
                status: BlockStatus::Exited(0),
                duration: None,
                cwd: None,
            });
        };
        record(&mut book, "ls ");
        record(&mut book, "ls\u{3000}");
        let bounds = HistoryCompletionBounds::default();
        assert_eq!(book.history_suffix("ls", bounds), None);
        record(&mut book, "ls -la ");
        record(&mut book, "ls  ");
        assert_eq!(book.history_suffix("ls", bounds), Some(" -la "));
        run(&mut book, "echo 'A → B'", "", 0);
        assert_eq!(book.history_suffix("echo", bounds), Some(" 'A → B'"));
    }

    #[test]
    fn history_completion_respects_min_and_max_length_bounds() {
        let mut book = BlockBook::new();
        run(&mut book, "echo ok", "", 0); // 7 chars
        run(&mut book, "echo hello world", "", 0); // 16 chars
        let long = format!("echo {}", "x".repeat(40)); // 45 chars
        run(&mut book, &long, "", 0);

        // Default bounds (2..=256) pick the newest matching command.
        let default_bounds = HistoryCompletionBounds::default();
        assert_eq!(
            book.history_suffix("echo", default_bounds),
            Some(&long[4..])
        );

        // Max length 20 skips the 45-char command and falls back to the 16-char one.
        let tight_max = HistoryCompletionBounds::new(2, 20);
        assert_eq!(book.history_suffix("echo", tight_max), Some(" hello world"));

        // Min length 10 skips "echo ok" (7 chars) as well.
        let mut short_only = BlockBook::new();
        run(&mut short_only, "echo ok", "", 0);
        assert_eq!(
            short_only.history_suffix("echo", HistoryCompletionBounds::new(10, 32)),
            None
        );

        // Bounds clamp into supported limits and keep max_len >= min_len.
        assert_eq!(
            HistoryCompletionBounds::new(0, 99_999),
            HistoryCompletionBounds {
                min_len: MIN_HISTORY_SUGGEST_MIN_LEN,
                max_len: MAX_HISTORY_SUGGEST_MAX_LEN,
            }
        );
        assert_eq!(
            HistoryCompletionBounds::new(40, 16),
            HistoryCompletionBounds {
                min_len: 40,
                max_len: 40,
            }
        );
    }

    #[test]
    fn a_submission_uses_the_open_prompt_but_never_reuses_a_sent_or_running_command() {
        let mut explicit = BlockBook::new();
        explicit.prompt_start(None);
        let prompt = explicit.submission_id(false, None);
        explicit.set_explicit_command("whoami".to_owned(), None);
        assert_ne!(explicit.submission_id(false, None), prompt);

        let mut book = BlockBook::new();
        book.prompt_start(None);
        book.input_start(ANCHOR, None);
        let first = book.submission_id(false, None);
        assert_eq!(first, book.open.as_ref().unwrap().id);
        let queued = book.submission_id(true, None);
        assert_ne!(first, queued);
        assert_eq!(book.submission_id(false, Some(first)), queued);
        book.output_start(None, ANCHOR, Instant::now(), None);
        assert_eq!(book.submission_id(false, None), queued);
        finish_with(&mut book, "done", 0);
        assert_eq!(book.cleared().submission_id(false, None), queued);
        assert!(book.submission_id(false, Some(queued)).get() > queued.get());
    }

    #[test]
    fn recent_blocks_borrow_only_the_requested_tail_including_a_running_command() {
        let mut book = BlockBook::default();
        run(&mut book, "first", "one", 0);
        run(&mut book, "second", "two", 0);
        start(&mut book, "third");

        let (count, mut recent) = book.recent(2);
        assert_eq!(count, 3);
        assert!(matches!(recent.next(), Some(Cow::Borrowed(block)) if block.command == "second"));
        assert!(matches!(recent.next(), Some(Cow::Owned(block)) if block.command == "third"));
        assert!(recent.next().is_none());
        assert_eq!(book.recent(0).1.count(), 0);
        assert_eq!(book.recent(1).1.next().unwrap().command, "third");
    }

    #[test]
    fn each_copy_part_is_exactly_its_range() {
        let block = CommandBlock {
            id: CommandBlockId(1),
            command: "cargo test".to_owned(),
            output: "ok\nall passed".to_owned(),
            output_omitted: true,
            status: BlockStatus::Exited(0),
            duration: None,
            cwd: None,
        };
        assert_eq!(block.copy_part(CopyPart::Command), "cargo test");
        assert_eq!(block.copy_part(CopyPart::Output), "ok\nall passed");
        assert_eq!(
            block.copy_part(CopyPart::Both),
            "cargo test\nok\nall passed"
        );
        let no_output = CommandBlock {
            output: String::new(),
            output_omitted: false,
            ..block.clone()
        };
        assert_eq!(no_output.copy_part(CopyPart::Output), "");
        assert_eq!(no_output.copy_part(CopyPart::Both), "cargo test");
        let no_command = CommandBlock {
            command: String::new(),
            ..block
        };
        assert_eq!(no_command.copy_part(CopyPart::Command), "");
        assert_eq!(no_command.copy_part(CopyPart::Both), "ok\nall passed");
    }

    #[test]
    fn the_generation_moves_on_every_add_update_and_eviction() {
        let mut book = BlockBook::new();
        let mut last = book.generation();
        let mut moved = |book: &BlockBook, what: &str| {
            assert_ne!(book.generation(), last, "{what} changes the generation");
            last = book.generation();
        };

        book.prompt_start(None);
        moved(&book, "a prompt");
        book.input_start(ANCHOR, None);
        moved(&book, "input start");
        book.set_scraped_command(Some("ls".to_owned()));
        moved(&book, "a new scraped command");
        book.output_start(None, ANCHOR, Instant::now(), None);
        moved(&book, "output start");
        let tail = |text: &str| OutputTail {
            text: text.to_owned(),
            omitted: false,
        };
        book.set_running_output(Some(tail("a")));
        moved(&book, "running output");
        let same = book.generation();
        book.set_running_output(Some(tail("a")));
        assert_eq!(book.generation(), same, "the same output is not a change");
        book.finish(
            Some(tail("a\nb")),
            ExitCodeField::Known(0),
            Instant::now(),
            None,
        );
        moved(&book, "a finished block");

        let cleared = book.cleared();
        assert_ne!(
            cleared.generation(),
            book.generation(),
            "a clear is a change"
        );

        // Filling the book past its limit evicts the oldest block on every add.
        for _ in 0..=MAX_FINISHED_BLOCKS {
            run(&mut book, "true", "", 0);
        }
        let first = book.finished[0].id;
        let before = book.generation();
        run(&mut book, "true", "", 0);
        assert!(book.get(first).is_none(), "the oldest block was evicted");
        assert_eq!(book.command_anchor(first), None);
        assert_eq!(book.positions.len(), book.finished.len());
        assert_ne!(
            book.generation(),
            before,
            "an eviction changes the generation"
        );
    }

    #[test]
    fn list_metadata_and_command_reads_do_not_materialize_retained_output() {
        let mut book = BlockBook::new();
        let retained = "output\n".repeat(4096);
        run(&mut book, "cargo test", &retained, 0);
        let finished = book.finished[0].clone();
        let meta = book
            .meta(finished.id)
            .expect("the finished block has metadata");
        assert_eq!(meta.id, finished.id);
        assert_eq!(meta.status, BlockStatus::Exited(0));
        assert_eq!(meta.duration, finished.duration);
        assert_eq!(
            book.command(finished.id).as_deref(),
            Some("cargo test"),
            "a row can read exactly the command without asking for the block"
        );

        start(&mut book, "cargo run");
        let running = book.open.as_ref().expect("a command is running").id;
        assert_eq!(
            book.meta(running).map(|meta| (meta.status, meta.duration)),
            Some((BlockStatus::Running, None))
        );
        assert_eq!(book.command(running).as_deref(), Some("cargo run"));
    }

    #[test]
    fn search_ids_lists_the_same_blocks_as_search_in_display_order() {
        let mut book = BlockBook::new();
        run(&mut book, "cargo build", "error: missing semicolon", 101);
        run(&mut book, "cargo test", "test result: ok", 0);
        start(&mut book, "cargo run");
        book.set_running_output(Some(OutputTail {
            text: "Compiling error-chain".to_owned(),
            omitted: false,
        }));

        let options = SearchOptions::literal();
        for (query, filter) in [
            ("", BlockFilter::All),
            ("cargo", BlockFilter::All),
            ("error", BlockFilter::All),
            ("ERROR", BlockFilter::Failed),
            ("", BlockFilter::Running),
            ("", BlockFilter::ExitedZero),
            ("nothing", BlockFilter::All),
        ] {
            let full: Vec<_> = book
                .search(query, filter, options)
                .unwrap()
                .into_iter()
                .map(|block| block.id)
                .collect();
            assert_eq!(
                book.search_ids(query, filter, options).unwrap(),
                full,
                "{query:?} under {filter:?}"
            );
        }
        let all = book.search_ids("", BlockFilter::All, options).unwrap();
        assert_eq!(all.len(), 3);
        assert!(
            all.windows(2).all(|pair| pair[0].get() < pair[1].get()),
            "oldest first, the running block last"
        );
        assert_eq!(
            book.search_ids("error", BlockFilter::All, options)
                .unwrap()
                .len(),
            2,
            "a finished and the running block both match"
        );

        let regex = SearchOptions {
            regex: true,
            ..options
        };
        let broken = book.search_ids("(", BlockFilter::All, regex).unwrap_err();
        assert_eq!(Err(broken), book.search("(", BlockFilter::All, regex));
    }

    #[test]
    fn rerun_check_separates_ready_running_empty_and_gone() {
        let mut book = BlockBook::new();
        start(&mut book, "make");
        let running = book
            .search_ids("", BlockFilter::All, SearchOptions::literal())
            .unwrap()[0];
        assert_eq!(book.rerun_check(running), RerunCheck::Running);
        finish_with(&mut book, "done", 0);
        assert_eq!(
            book.rerun_check(running),
            RerunCheck::Ready("make".to_owned())
        );

        run(&mut book, "", "", 0);
        let empty = book.finished.last().unwrap().id;
        assert_eq!(book.rerun_check(empty), RerunCheck::Empty);
        assert_eq!(book.rerun_check(CommandBlockId(9_999)), RerunCheck::Gone);
    }

    fn events(bytes: &[u8]) -> Vec<Segment> {
        IntegrationSplitter::new().push(bytes)
    }

    fn osc(payload: &str) -> Vec<u8> {
        let mut bytes = b"\x1b]".to_vec();
        bytes.extend_from_slice(payload.as_bytes());
        bytes.push(0x07);
        bytes
    }

    fn directory(path: &str) -> Vec<u8> {
        let mut bytes = b"\x1b]7;file://host".to_vec();
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0x07);
        bytes
    }

    #[test]
    fn local_start_directory_checks_host_and_path_before_launch() {
        let cwd = std::env::current_dir().unwrap();
        let path = cwd.to_str().unwrap().replace('\\', "/");
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        let parse = |host: &str| {
            WorkingDirectory::parse(format!("file://{host}{path}").as_bytes()).unwrap()
        };
        for host in ["localhost", &local_host_name().unwrap()] {
            assert_eq!(parse(host).local_start_directory(), Some(cwd.as_path()));
        }
        assert!(parse("foreign.invalid").local_start_directory().is_none());
        let local_file = WorkingDirectory {
            authority: String::new(),
            path: cwd.join("Cargo.toml").to_string_lossy().into_owned(),
        };
        assert!(local_file.local_start_directory().is_none());
    }

    #[test]
    fn osc_7_yields_only_a_directory_with_one_round_of_decoding() {
        for (encoded, path) in [
            ("/var/log", "/var/log"),
            ("/home/dev/%E6%96%87%E6%A1%A3%20dir", "/home/dev/文档 dir"),
            ("/home/%2520", "/home/%20"),
        ] {
            assert_eq!(
                events(&directory(encoded)),
                vec![Segment::Directory(WorkingDirectory {
                    authority: "host".into(),
                    path: path.into(),
                })],
                "{encoded}"
            );
        }
    }

    #[test]
    fn an_osc_7_split_between_reads_is_still_one_report() {
        let mut splitter = IntegrationSplitter::new();
        assert!(splitter.push(b"\x1b]7;file://ser").is_empty());
        assert!(splitter.push(b"ver/va").is_empty());
        let segments = splitter.push(b"r/log\x1b\\tail");
        assert_eq!(
            segments,
            vec![
                Segment::Directory(WorkingDirectory {
                    authority: "server".to_owned(),
                    path: "/var/log".to_owned(),
                }),
                Segment::Bytes(b"tail".to_vec()),
            ],
            "a BEL and an ST terminator are the same report"
        );
    }

    #[test]
    fn an_unusable_osc_7_report_is_not_a_directory() {
        // A relative path, a foreign scheme, a missing path, a control character, a
        // broken escape and an over-long path all say nothing about where the shell is.
        for body in [
            "7;file://hostrelative",
            "7;https://host/var/log",
            "7;file://host",
            "7;file://host/var/\u{1}log",
            "7;file://host/var/%zz",
            "7;file://host/var/%00",
            "7;/var/log",
        ] {
            let segments = events(&osc(body));
            assert!(
                !segments
                    .iter()
                    .any(|segment| matches!(segment, Segment::Directory(_))),
                "{body} is not a usable working directory"
            );
            assert!(
                segments
                    .iter()
                    .all(|segment| !matches!(segment, Segment::Event(_))),
                "{body} is not a command marker either"
            );
        }
        let long = format!("7;file://host/{}", "a".repeat(5000));
        assert!(
            !events(&osc(&long))
                .iter()
                .any(|segment| matches!(segment, Segment::Directory(_)))
        );
    }

    #[test]
    fn a_windows_osc_7_drive_path_is_normalized() {
        for (body, expected) in [
            ("7;file:///C:/Users/demo", "C:/Users/demo"),
            ("7;file://localhost/C:/Users/demo", "C:/Users/demo"),
            ("7;file://DESKTOP-01/D:/work/my%20repo", "D:/work/my repo"),
            ("7;file:///C%3A/Users/demo", "C:/Users/demo"),
            ("7;file:///C:/", "C:/"),
            ("7;file:///C:", "C:/"),
            ("7;file:///C:\\Users\\demo", "C:/Users/demo"),
            ("7;file://C:/Users/demo", "C:/Users/demo"),
        ] {
            let segments = events(&osc(body));
            assert_eq!(
                segments,
                vec![Segment::Directory(WorkingDirectory {
                    authority: if body.starts_with("7;file://DESKTOP-01/") {
                        "DESKTOP-01".into()
                    } else if body.starts_with("7;file://localhost/") {
                        "localhost".into()
                    } else {
                        String::new()
                    },
                    path: expected.to_owned(),
                })],
                "failed for {body}"
            );
        }
        for invalid in [
            "7;file:///C:/Users/%00",
            "7;file:///C:/Users/\u{1}ctrl",
            "7;file:///C:/Users/%zz",
            "7;file://C:relative",
        ] {
            assert!(
                !events(&osc(invalid))
                    .iter()
                    .any(|segment| matches!(segment, Segment::Directory(_))),
                "{invalid} must be rejected"
            );
        }
    }

    #[test]
    fn a_kitty_command_is_taken_out_whole_even_when_cut_between_reads() {
        let mut splitter = IntegrationSplitter::new();
        let stream = b"before\x1b_Ga=T,i=1;AAAA\x1b\\after";
        let mut segments = Vec::new();
        for chunk in stream.chunks(3) {
            segments.extend(splitter.push(chunk));
        }
        let mut bytes = Vec::new();
        let mut commands = Vec::new();
        for segment in segments {
            match segment {
                Segment::Bytes(chunk) => bytes.extend(chunk),
                Segment::Kitty(command) => commands.push(command),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(bytes, b"beforeafter");
        assert_eq!(commands, vec![b"a=T,i=1;AAAA".to_vec()]);
    }

    #[test]
    fn unhandled_osc_apc_csi_and_device_controls_reach_the_grid_unchanged() {
        for bytes in [
            &b"\x1b]0;a title\x07\x1b]52;c;Zm9v\x07text"[..],
            b"hello \x1b]0;title\x07\x1b[31m",
            b"\x1bP$q q\x1b\\",
            b"\x1bP+q544e\x1b\\",
            b"\x1bP1;2|x\x1b\\",
            b"\x1b_other apc\x1b\\",
            b"\x1b[1;31mred\x1b[0m",
            b"\x1b[161t",
        ] {
            let joined: Vec<u8> = events(bytes)
                .into_iter()
                .flat_map(|segment| match segment {
                    Segment::Bytes(chunk) => chunk,
                    other => panic!("unexpected {other:?}"),
                })
                .collect();
            assert_eq!(joined, bytes);
        }
    }

    #[test]
    fn a_kitty_command_cut_by_another_escape_or_cancelled_is_dropped_silently() {
        let segments = events(b"\x1b_Ga=T,i=1;AAAA\x1b[31mred");
        assert_eq!(segments, vec![Segment::Bytes(b"\x1b[31mred".to_vec())]);
        let segments = events(b"\x1b_Ga=T,i=1;AA\x18after");
        assert_eq!(segments, vec![Segment::Bytes(b"after".to_vec())]);
    }

    #[test]
    fn an_oversized_kitty_command_keeps_only_its_control_keys() {
        let mut splitter = IntegrationSplitter::new();
        assert!(splitter.push(b"\x1b_Ga=T,i=9,f=32;").is_empty());
        let block = vec![b'A'; 1024 * 1024];
        for _ in 0..(MAX_KITTY_COMMAND_BYTES / block.len()) + 1 {
            assert!(splitter.push(&block).is_empty());
        }
        let segments = splitter.push(b"\x1b\\tail");
        assert_eq!(
            segments,
            vec![
                Segment::KittyDropped {
                    control: b"a=T,i=9,f=32".to_vec()
                },
                Segment::Bytes(b"tail".to_vec()),
            ]
        );
    }

    #[test]
    fn the_cell_size_query_is_taken_out_even_when_cut() {
        let mut splitter = IntegrationSplitter::new();
        assert!(!splitter.can_pass_through(b"a\x1b[16t"));
        assert!(!splitter.can_pass_through(b"a\x1b[1"));
        assert!(splitter.can_pass_through(b"a\x1b[1m\x1b[16;1H"));
        let mut segments = splitter.push(b"a\x1b[1");
        segments.extend(splitter.push(b"6tb"));
        assert_eq!(
            segments,
            vec![
                Segment::Bytes(b"a".to_vec()),
                Segment::CellSizeQuery,
                Segment::Bytes(b"b".to_vec()),
            ]
        );
    }

    #[test]
    fn osc_133_markers_are_events_and_a_split_marker_is_one_event() {
        let mut splitter = IntegrationSplitter::new();
        let mut first = b"\x1b]13".to_vec();
        assert!(splitter.push(&first).is_empty(), "a cut OSC is held");
        first.clear();
        let rest = b"3;D;0\x07tail";
        let segments = splitter.push(rest);
        assert_eq!(
            segments,
            vec![
                Segment::Event(IntegrationEvent::CommandFinished {
                    exit: ExitCodeField::Known(0),
                }),
                Segment::Bytes(b"tail".to_vec()),
            ]
        );
    }

    #[test]
    fn exit_fields_keep_missing_and_garbage_apart_from_a_real_code() {
        let missing = events(&osc("133;D"));
        let garbage = events(&osc("133;D;nope"));
        let code = events(&osc("133;D;7"));
        assert_eq!(
            missing,
            vec![Segment::Event(IntegrationEvent::CommandFinished {
                exit: ExitCodeField::Missing,
            })]
        );
        assert_eq!(
            garbage,
            vec![Segment::Event(IntegrationEvent::CommandFinished {
                exit: ExitCodeField::Unreadable,
            })]
        );
        assert_eq!(
            code,
            vec![Segment::Event(IntegrationEvent::CommandFinished {
                exit: ExitCodeField::Known(7),
            })]
        );
    }

    #[test]
    fn an_explicit_command_keeps_an_escaped_semicolon() {
        let segments = events(&osc(r"633;E;echo\x3bhi;nonce"));
        assert_eq!(
            segments,
            vec![Segment::Event(IntegrationEvent::CommandText(
                "echo;hi".to_owned()
            ))]
        );
    }

    #[test]
    fn st_terminated_markers_match_bel_terminated_ones() {
        let bytes = b"\x1b]133;A\x1b\\";
        assert_eq!(
            events(bytes),
            vec![Segment::Event(IntegrationEvent::PromptStart)]
        );
    }

    #[test]
    fn unknown_is_not_success_and_only_a_zero_code_is() {
        assert!(!BlockStatus::Running.is_success());
        assert!(!BlockStatus::Unknown.is_success());
        assert!(!BlockStatus::Exited(1).is_success());
        assert!(BlockStatus::Exited(0).is_success());
        assert!(!BlockFilter::ExitedZero.matches(BlockStatus::Unknown));
        assert!(!BlockFilter::ExitedZero.matches(BlockStatus::Running));
        assert!(BlockFilter::ExitedZero.matches(BlockStatus::Exited(0)));
    }

    #[test]
    fn only_an_end_marker_that_closes_a_command_reports_one() {
        let mut book = BlockBook::new();
        let now = Instant::now();
        let anchor = GridAnchor {
            stable: 0,
            column: 0,
        };
        // Nothing was running, so an end marker reports no completion.
        assert!(!book.finish(None, ExitCodeField::Known(0), now, None));

        book.prompt_start(None);
        book.input_start(anchor, None);
        book.set_explicit_command("true".to_owned(), None);
        book.output_start(None, anchor, now, None);
        assert!(
            book.finish(None, ExitCodeField::Known(0), now, None),
            "a running command the shell ended is one reported completion"
        );

        // A new prompt without an end marker closes the block as unknown, and that is
        // not something the shell reported as ended.
        book.prompt_start(None);
        book.input_start(anchor, None);
        book.set_explicit_command("sleep 5".to_owned(), None);
        book.output_start(None, anchor, now, None);
        book.prompt_start(None);
        // Nor is an end marker that arrives at a bare prompt: no command ran.
        assert!(!book.finish(None, ExitCodeField::Missing, now, None));
        assert_eq!(
            book.recent(usize::MAX)
                .1
                .filter(|block| !block.command.is_empty())
                .map(|block| block.status)
                .collect::<Vec<_>>(),
            vec![BlockStatus::Exited(0), BlockStatus::Unknown],
            "the reported end kept its code, and the interrupted command stayed unknown"
        );
    }

    #[test]
    fn markers_repeated_by_a_second_integration_keep_one_block_per_command() {
        let now = Instant::now();
        let anchor = GridAnchor {
            stable: 0,
            column: 0,
        };
        let finish =
            |book: &mut BlockBook, code| book.finish(None, ExitCodeField::Known(code), now, None);
        // Two integrations reporting every marker twice, back to back.
        let mut book = BlockBook::new();
        book.prompt_start(None);
        book.prompt_start(None);
        book.input_start(anchor, None);
        book.input_start(anchor, None);
        for (command, code) in [("false", 1), ("true", 0)] {
            book.set_explicit_command(command.to_owned(), None);
            book.set_explicit_command(command.to_owned(), None);
            book.output_start(None, anchor, now, None);
            book.output_start(None, anchor, now, None);
            assert!(
                finish(&mut book, code),
                "the first end marker ends the command"
            );
            assert!(!finish(&mut book, code), "the repeat ends nothing");
            book.prompt_start(None);
            // The second integration's end marker arrives after the new prompt.
            assert!(!finish(&mut book, code));
            book.prompt_start(None);
            book.input_start(anchor, None);
            book.input_start(anchor, None);
        }
        // One integration reports its prompt and input start, then the other.
        book.prompt_start(None);
        book.input_start(anchor, None);
        book.set_explicit_command("ls".to_owned(), None);
        book.output_start(None, anchor, now, None);
        assert!(finish(&mut book, 0));
        book.prompt_start(None);
        book.input_start(anchor, None);
        book.prompt_start(None);
        book.input_start(anchor, None);

        let blocks: Vec<_> = book
            .recent(usize::MAX)
            .1
            .filter(|block| block.status != BlockStatus::Running)
            .map(|block| (block.command.clone(), block.status))
            .collect();
        assert_eq!(
            blocks,
            vec![
                ("false".to_owned(), BlockStatus::Exited(1)),
                ("true".to_owned(), BlockStatus::Exited(0)),
                ("ls".to_owned(), BlockStatus::Exited(0)),
            ],
            "no empty or unknown block is invented by a repeated marker"
        );
        assert!(book.in_input(), "the last prompt is still open for input");
    }

    fn notices(segments: &[Segment]) -> Vec<ProgramNotice> {
        segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Notice(notice) => Some(notice.clone()),
                _ => None,
            })
            .collect()
    }

    fn plain(segments: &[Segment]) -> Vec<u8> {
        segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Bytes(bytes) => Some(bytes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn osc9_and_osc777_notify_become_notices_and_never_reach_the_grid() {
        let segments = events(b"a\x1b]9;hello\x1b\\b");
        assert_eq!(
            notices(&segments),
            vec![ProgramNotice {
                title: None,
                body: "hello".into()
            }]
        );
        assert_eq!(plain(&segments), b"ab");

        let segments = events(&osc("777;notify;Build;done in 3m"));
        assert_eq!(
            notices(&segments),
            vec![ProgramNotice {
                title: Some("Build".into()),
                body: "done in 3m".into()
            }]
        );
        assert!(plain(&segments).is_empty());

        // A title without a body is still something to say.
        let segments = events(&osc("777;notify;Only title"));
        assert_eq!(
            notices(&segments),
            vec![ProgramNotice {
                title: None,
                body: "Only title".into()
            }]
        );
    }

    #[test]
    fn conemu_commands_and_other_777_requests_stay_with_the_grid_parser() {
        for payload in ["9;4;1;50", "9;9;C:\\work", "9;12", "777;preexec", "9;   "] {
            let bytes = osc(payload);
            let segments = events(&bytes);
            assert!(notices(&segments).is_empty(), "{payload} is not a notice");
            assert_eq!(plain(&segments), bytes, "{payload} goes on unchanged");
        }
    }

    #[test]
    fn a_notice_cut_between_reads_is_one_notice() {
        let mut splitter = IntegrationSplitter::new();
        let mut segments = splitter.push(b"out\x1b]777;noti");
        assert!(notices(&segments).is_empty());
        segments.extend(splitter.push(b"fy;T;B\x1b"));
        segments.extend(splitter.push(b"\\more"));
        assert_eq!(
            notices(&segments),
            vec![ProgramNotice {
                title: Some("T".into()),
                body: "B".into()
            }]
        );
        assert_eq!(plain(&segments), b"outmore");
    }

    #[test]
    fn notice_text_loses_control_characters_and_is_cut_to_length() {
        let segments = events(&osc("9;be\u{1}ll\u{7f}  "));
        assert_eq!(notices(&segments)[0].body, "bell");

        let long_body = "x".repeat(MAX_NOTICE_BODY + 50);
        let long_title = "t".repeat(MAX_NOTICE_TITLE + 50);
        let segments = events(&osc(&format!("777;notify;{long_title};{long_body}")));
        let notice = &notices(&segments)[0];
        assert_eq!(notice.body.chars().count(), MAX_NOTICE_BODY);
        assert_eq!(
            notice.title.as_deref().map(|title| title.chars().count()),
            Some(MAX_NOTICE_TITLE)
        );

        // Invalid UTF-8 is replaced, not dropped wholesale.
        let segments = events(b"\x1b]9;caf\xe9!\x07");
        assert_eq!(notices(&segments)[0].body, "caf\u{fffd}!");
    }

    #[test]
    fn a_sixel_image_is_taken_out_whole_and_the_text_around_it_stays() {
        let mut splitter = IntegrationSplitter::new();
        let mut segments = splitter.push(b"before\x1bP0;1");
        segments.extend(splitter.push(b"q#1~"));
        segments.extend(splitter.push(b"~\x1b"));
        segments.extend(splitter.push(b"\\after"));
        let images: Vec<_> = segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Sixel { params, data } => Some((params.clone(), data.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(images, vec![(b"0;1".to_vec(), b"#1~~".to_vec())]);
        assert_eq!(plain(&segments), b"beforeafter");
    }

    #[test]
    fn an_image_past_the_byte_limit_is_skipped_to_its_end() {
        let mut splitter = IntegrationSplitter::new();
        let mut segments = splitter.push(b"\x1bPq");
        let chunk = vec![b'~'; 1024 * 1024];
        for _ in 0..=(MAX_SIXEL_BYTES / chunk.len()) {
            segments.extend(splitter.push(&chunk));
        }
        segments.extend(splitter.push(b"\x1b\\next"));
        assert!(segments.iter().any(|s| matches!(s, Segment::SixelDropped)));
        assert!(!segments.iter().any(|s| matches!(s, Segment::Sixel { .. })));
        assert_eq!(plain(&segments), b"next");
        assert!(
            splitter.sixel.is_none(),
            "nothing is held after the terminator"
        );
    }

    #[test]
    fn an_image_without_its_terminator_ends_at_the_next_escape_and_output_goes_on() {
        let mut splitter = IntegrationSplitter::new();
        let mut segments = splitter.push(b"\x1bPq#1~~");
        segments.extend(splitter.push(b"\r\n\x1b[31mprompt$ \x1b[0mls\r\n"));
        assert!(
            segments
                .iter()
                .any(|s| matches!(s, Segment::Sixel { data, .. } if data == b"#1~~\r\n")),
            "{segments:?}"
        );
        assert_eq!(plain(&segments), b"\x1b[31mprompt$ \x1b[0mls\r\n");
        assert!(splitter.sixel.is_none());
    }

    #[test]
    fn an_escape_at_the_end_of_a_read_that_is_not_the_terminator_is_output_again() {
        let mut splitter = IntegrationSplitter::new();
        let mut segments = splitter.push(b"\x1bPq#1~\x1b");
        segments.extend(splitter.push(b"[1mbold"));
        assert!(segments.iter().any(|s| matches!(s, Segment::Sixel { .. })));
        assert_eq!(plain(&segments), b"\x1b[1mbold");
    }

    #[test]
    fn can_or_sub_cancels_an_image_and_what_follows_is_output() {
        for cancel in [0x18u8, 0x1a] {
            let mut splitter = IntegrationSplitter::new();
            let mut bytes = b"\x1bPq#1~~".to_vec();
            bytes.push(cancel);
            bytes.extend_from_slice(b"text");
            let segments = splitter.push(&bytes);
            assert!(segments.iter().any(|s| matches!(s, Segment::SixelDropped)));
            assert!(!segments.iter().any(|s| matches!(s, Segment::Sixel { .. })));
            assert_eq!(plain(&segments), b"text");
        }
    }

    #[test]
    fn block_book_captures_and_retains_cwd_on_open_and_finished_blocks() {
        let mut book = BlockBook::new();
        let now = Instant::now();

        book.prompt_start(Some("/home/ops"));
        book.set_directory("/var/log");
        book.input_start(ANCHOR, Some("/var/log"));
        book.set_explicit_command("tail -n 5 syslog".to_owned(), Some("/var/log"));
        book.output_start(None, ANCHOR, now, Some("/var/log"));

        // Running snapshot and search both expose the captured cwd.
        let running = book.recent(1).1.next().unwrap();
        assert_eq!(running.cwd.as_deref(), Some("/var/log"));
        let searched = book
            .search("syslog", BlockFilter::Running, SearchOptions::literal())
            .unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].cwd.as_deref(), Some("/var/log"));

        // Mid-output directory change keeps the starting cwd on the running block.
        book.set_directory("/tmp");
        assert_eq!(
            book.recent(1).1.next().unwrap().cwd.as_deref(),
            Some("/var/log")
        );

        assert!(book.finish(None, ExitCodeField::Known(0), now, Some("/tmp")));
        assert_eq!(
            book.last_finished().unwrap().cwd.as_deref(),
            Some("/var/log")
        );

        // Next prompt picks up the updated directory.
        book.prompt_start(Some("/tmp"));
        book.input_start(ANCHOR, Some("/tmp"));
        book.set_explicit_command("ls".to_owned(), Some("/tmp"));
        book.output_start(None, ANCHOR, now, Some("/tmp"));
        assert!(book.finish(None, ExitCodeField::Known(0), now, Some("/tmp")));
        assert_eq!(book.last_finished().unwrap().cwd.as_deref(), Some("/tmp"));
    }
}
