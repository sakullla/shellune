//! Saved workspace layout (R4).
//!
//! A snapshot records tabs, the pane tree and the context panel. Restoring it
//! builds pending panes only: a remote pane remembers which host it belongs to,
//! and a local pane remembers which shell it would start. No process is spawned,
//! no socket is opened and no forwarding rule is started. A pane whose host was
//! deleted stays in the tree as a local problem so the rest of the workspace can
//! still be repaired.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::host::ProtocolKind;
use crate::ids::{HostId, PaneId, TabId};

/// The v1 format written by earlier builds (single-window layout without bounds).
pub const WORKSPACE_V1_FORMAT_VERSION: u32 = 1;

/// The multi-window format with bounds (v2).
///
/// It is still what this build writes for a snapshot that holds nothing newer, so
/// such a file stays byte-for-byte what an earlier build wrote and keeps opening
/// there.
pub const WORKSPACE_V2_FORMAT_VERSION: u32 = 2;

/// The newest workspace format: the one this build reads up to (R6).
///
/// It is written only when a snapshot holds what an earlier build cannot read - a
/// local pane that names its shell profile, or a Telnet pane - because an earlier
/// build refuses a pane it does not know and would then show none of the layout. A
/// newer version is refused by an earlier build as a newer file, which it leaves
/// unchanged, instead of being misread as a damaged one.
pub const WORKSPACE_FORMAT_VERSION: u32 = 3;

/// The longest name a user can give one tab, in characters.
///
/// The limit keeps a tab strip readable and the snapshot bounded. A longer name is
/// cut here rather than refused, so the name is still applied; the cut is not silent,
/// because the dialog that sets the name says so before saving and again when it
/// saved a shortened name.
pub const MAX_TAB_NAME_CHARS: usize = 64;

/// The name a tab stores for what was typed: trimmed, and cut to
/// [`MAX_TAB_NAME_CHARS`].
///
/// The model and the dialog that asks for the name both call this, so the name the
/// dialog shows after saving is exactly the name the tab kept.
#[must_use]
pub fn tab_name_in_limits(title: &str) -> String {
    title
        .trim()
        .chars()
        .take(MAX_TAB_NAME_CHARS)
        .collect::<String>()
}

/// The longest title a program can give its tab or window, in characters.
pub const MAX_PROGRAM_TITLE_CHARS: usize = 128;

/// Whether `c` is an invisible format character (Unicode general category Cf).
///
/// The table is written out rather than pulled from a Unicode crate: it covers
/// every Cf code point, so a title cannot hide or reorder text with one.
fn is_format_character(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Whether `c` takes up a cell or none but draws nothing, though it is neither
/// whitespace nor a format character: the Hangul fillers, the blank Braille
/// pattern and the combining grapheme joiner.
fn is_blank_lookalike(c: char) -> bool {
    matches!(
        c,
        '\u{3164}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{FFA0}'
            | '\u{2800}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{180E}'
    )
}

/// Whether `c` hides or reorders text without drawing anything: every format
/// character and every blank lookalike a remote title could use to disguise
/// itself or look empty. The zero-width joiner stays, because emoji sequences
/// need it.
fn hides_or_reorders(c: char) -> bool {
    c != '\u{200D}' && (is_format_character(c) || is_blank_lookalike(c))
}

/// The title a program set with OSC 0/2, made safe to show on a tab or a window.
///
/// Control characters become spaces, format characters (bidi controls, zero-width
/// characters, tags) and blank lookalikes are dropped, runs of whitespace fold into one space, and the result is trimmed and
/// cut to [`MAX_PROGRAM_TITLE_CHARS`]. `None` when nothing visible is left, which a
/// caller treats like the program resetting its title.
#[must_use]
pub fn program_title_in_limits(raw: &str) -> Option<String> {
    let mut title = String::with_capacity(raw.len().min(MAX_PROGRAM_TITLE_CHARS * 4));
    let mut chars = 0;
    let mut pending_space = false;
    for c in raw.chars() {
        if hides_or_reorders(c) {
            continue;
        }
        if c.is_control() || c.is_whitespace() {
            pending_space = !title.is_empty();
            continue;
        }
        if pending_space {
            if chars + 1 >= MAX_PROGRAM_TITLE_CHARS {
                break;
            }
            title.push(' ');
            chars += 1;
            pending_space = false;
        }
        if chars >= MAX_PROGRAM_TITLE_CHARS {
            break;
        }
        title.push(c);
        chars += 1;
    }
    // A joiner on its own draws nothing either.
    title.chars().any(|c| c != '\u{200D}').then_some(title)
}

/// A colour a user can give a tab to tell it apart from its neighbours.
///
/// The set is closed on purpose, like the host avatar pairs: the view checks each
/// value's contrast in both palettes, so a tab can never be tinted with a colour
/// that disappears into the surface it is drawn on. The colour only helps a person
/// find a tab again; the target, the kind and the state are still written out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabAccent {
    /// Blue.
    Iris,
    /// Violet.
    Violet,
    /// Teal.
    Teal,
    /// Yellow-green.
    Lime,
    /// Orchid pink.
    Orchid,
    /// Warm clay.
    Clay,
}

impl TabAccent {
    /// Every colour, in the order the picker offers them.
    pub const ALL: [Self; 6] = [
        Self::Iris,
        Self::Violet,
        Self::Teal,
        Self::Lime,
        Self::Orchid,
        Self::Clay,
    ];

    /// The next colour, wrapping around, so one control can step through all of them.
    #[must_use]
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|accent| *accent == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

/// Classic grid, or the optional shell-integration presentation.
///
/// The mode is a preference. Restoring it does not replay terminal contents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalMode {
    /// The plain terminal.
    #[default]
    Classic,
    /// Command blocks, when the shell can support them. Still not a live session.
    Integrated,
}

/// How a split divides its two children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    /// The children sit side by side.
    LeftRight,
    /// The children sit one above the other.
    TopBottom,
}

/// Share of a split given to the first child, in ten-thousandths.
///
/// An integer keeps the snapshot comparable and exact. `1` and `9999` are the
/// extremes; `0` and `10000` would hide a child, so they are rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct SplitRatio(u16);

impl SplitRatio {
    /// Validates a share.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::RatioOutOfRange`] when `value` is `0` or
    /// greater than `9999`.
    pub const fn new(value: u16) -> Result<Self, WorkspaceBuildError> {
        if value >= 1 && value <= 9999 {
            Ok(Self(value))
        } else {
            Err(WorkspaceBuildError::RatioOutOfRange { value })
        }
    }

    /// The stored share.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The first child's fraction of the split, in `0.0..=1.0` exclusive of the ends.
    #[must_use]
    pub fn first_fraction(self) -> f64 {
        f64::from(self.0) / 10_000.0
    }
}

impl TryFrom<u16> for SplitRatio {
    type Error = WorkspaceBuildError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<SplitRatio> for u16 {
    fn from(ratio: SplitRatio) -> Self {
        ratio.0
    }
}

/// What a pane will connect to once the user asks. Not a running session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PaneTarget {
    /// A local shell that has not been started.
    Local {
        /// Shell executable, or `None` for the platform default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
        /// The name of the shell profile the pane was started from, when the program
        /// alone does not say which one: two WSL distributions both run `wsl.exe`
        /// (R6). A snapshot that holds one is written in the newest format.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    /// A saved host that has not been dialed.
    Remote {
        /// The host the pane belongs to.
        host: HostId,
    },
    /// A saved RDP connection that has not been dialed (R18).
    ///
    /// Restoring a snapshot builds this value and stops there: no library context, no
    /// certificate question and no socket exists until the user starts the pane.
    Rdp {
        /// The saved connection the pane belongs to.
        host: HostId,
    },
    /// A saved VNC connection that has not been dialed (R18).
    Vnc {
        /// The saved connection the pane belongs to.
        host: HostId,
    },
    /// A saved serial connection whose device has not been opened (R21).
    ///
    /// Opening a device can take an exclusive lock on a real port, so restore never
    /// does it: the pane waits for the user exactly like a desktop one.
    Serial {
        /// The saved connection whose device the pane would open.
        host: HostId,
    },
    /// A saved Telnet connection that has not been dialed (R6).
    Telnet {
        /// The saved connection the pane belongs to.
        host: HostId,
    },
}

impl PaneTarget {
    /// A local shell. A blank path means the platform default.
    #[must_use]
    pub fn local(shell: Option<String>) -> Self {
        Self::local_profile(shell, None)
    }

    /// A local shell started from the named profile (R6). A blank path means the
    /// platform default, and a blank name means no profile.
    #[must_use]
    pub fn local_profile(shell: Option<String>, profile: Option<String>) -> Self {
        Self::Local {
            shell: non_blank(shell),
            profile: non_blank(profile),
        }
    }

    /// A remote host. The id is stored; no connection is opened.
    #[must_use]
    pub fn remote(host: HostId) -> Self {
        Self::Remote { host }
    }

    /// The shell profile name when this pane is local and names one (R6).
    #[must_use]
    pub fn profile(&self) -> Option<&str> {
        match self {
            Self::Local { profile, .. } => profile.as_deref(),
            Self::Remote { .. }
            | Self::Rdp { .. }
            | Self::Vnc { .. }
            | Self::Serial { .. }
            | Self::Telnet { .. } => None,
        }
    }

    /// Whether an earlier build than the newest format cannot read this target: a
    /// profile name or a Telnet pane (R6).
    fn needs_newest_format(&self) -> bool {
        match self {
            Self::Local { profile, .. } => profile.is_some(),
            Self::Telnet { .. } => true,
            Self::Remote { .. } | Self::Rdp { .. } | Self::Vnc { .. } | Self::Serial { .. } => {
                false
            }
        }
    }

    /// The shell path when this pane is local.
    #[must_use]
    pub fn shell(&self) -> Option<&str> {
        match self {
            Self::Local { shell, .. } => shell.as_deref(),
            Self::Remote { .. }
            | Self::Rdp { .. }
            | Self::Vnc { .. }
            | Self::Serial { .. }
            | Self::Telnet { .. } => None,
        }
    }

    /// A saved RDP connection. The id is stored; no connection is opened.
    #[must_use]
    pub fn rdp(host: HostId) -> Self {
        Self::Rdp { host }
    }

    /// A saved VNC connection. The id is stored; no connection is opened.
    #[must_use]
    pub fn vnc(host: HostId) -> Self {
        Self::Vnc { host }
    }

    /// A saved serial connection. The id is stored; no device is opened.
    #[must_use]
    pub fn serial(host: HostId) -> Self {
        Self::Serial { host }
    }

    /// A saved Telnet connection. The id is stored; no connection is opened.
    #[must_use]
    pub fn telnet(host: HostId) -> Self {
        Self::Telnet { host }
    }

    /// The saved connection id when this pane is not a local shell.
    ///
    /// Every protocol keeps the same identity it has in the host book, which is what
    /// lets one restored pane be matched to one saved connection.
    #[must_use]
    pub fn host(&self) -> Option<HostId> {
        match self {
            Self::Remote { host }
            | Self::Rdp { host }
            | Self::Vnc { host }
            | Self::Serial { host }
            | Self::Telnet { host } => Some(*host),
            Self::Local { .. } => None,
        }
    }

    /// The protocol this pane would speak, or `None` for a local shell.
    #[must_use]
    pub fn protocol(&self) -> Option<ProtocolKind> {
        match self {
            Self::Local { .. } => None,
            Self::Remote { .. } => Some(ProtocolKind::Ssh),
            Self::Rdp { .. } => Some(ProtocolKind::Rdp),
            Self::Vnc { .. } => Some(ProtocolKind::Vnc),
            Self::Serial { .. } => Some(ProtocolKind::Serial),
            Self::Telnet { .. } => Some(ProtocolKind::Telnet),
        }
    }
}

/// One leaf pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneLeaf {
    id: PaneId,
    mode: TerminalMode,
    target: PaneTarget,
}

impl PaneLeaf {
    /// Stable id inside the snapshot.
    #[must_use]
    pub fn id(&self) -> PaneId {
        self.id
    }

    /// Terminal presentation to restore. Not live output.
    #[must_use]
    pub fn mode(&self) -> TerminalMode {
        self.mode
    }

    /// What a later, explicit connect would open.
    #[must_use]
    pub fn target(&self) -> &PaneTarget {
        &self.target
    }
}

/// A pane tree: a leaf, or a split of two trees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case", deny_unknown_fields)]
pub enum PaneNode {
    /// A single pane.
    Leaf {
        /// The pane.
        pane: PaneLeaf,
    },
    /// Two children.
    Split {
        /// Which way the children are arranged.
        axis: SplitAxis,
        /// Share of the first child.
        ratio: SplitRatio,
        /// The first child.
        first: Box<PaneNode>,
        /// The second child.
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    /// A leaf pane with a fresh id.
    #[must_use]
    pub fn leaf(target: PaneTarget, mode: TerminalMode) -> Self {
        Self::leaf_with_id(PaneId::new(), target, mode)
    }

    /// A leaf that keeps an id the workspace already uses.
    ///
    /// Saving a snapshot must not mint a new id for a pane that already has one.
    /// The id is only a name: this does not start a process or a connection.
    #[must_use]
    pub fn leaf_with_id(id: PaneId, target: PaneTarget, mode: TerminalMode) -> Self {
        Self::Leaf {
            pane: PaneLeaf { id, mode, target },
        }
    }

    /// A split.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::RatioOutOfRange`] when `ratio` is not in `1..=9999`.
    pub fn split(
        axis: SplitAxis,
        ratio: u16,
        first: Self,
        second: Self,
    ) -> Result<Self, WorkspaceBuildError> {
        Ok(Self::Split {
            axis,
            ratio: SplitRatio::new(ratio)?,
            first: Box::new(first),
            second: Box::new(second),
        })
    }

    fn contains(&self, id: PaneId) -> bool {
        match self {
            Self::Leaf { pane } => pane.id == id,
            Self::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    fn needs_newest_format(&self) -> bool {
        match self {
            Self::Leaf { pane } => pane.target.needs_newest_format(),
            Self::Split { first, second, .. } => {
                first.needs_newest_format() || second.needs_newest_format()
            }
        }
    }
}

/// A trimmed text, or `None` when it is blank.
fn non_blank(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Which context panel is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelSection {
    /// No section selected.
    #[default]
    None,
    /// Saved hosts.
    Hosts,
    /// File browser.
    Files,
    /// Transfers.
    Transfers,
    /// Forwarding rules.
    Forwards,
}

/// The context panel as it was arranged. Visibility is not a running task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelConfig {
    visible: bool,
    section: PanelSection,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            visible: false,
            section: PanelSection::None,
        }
    }
}

impl PanelConfig {
    /// A panel arrangement.
    #[must_use]
    pub fn new(visible: bool, section: PanelSection) -> Self {
        Self { visible, section }
    }

    /// Whether the panel was shown.
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Which section was selected.
    #[must_use]
    pub fn section(&self) -> PanelSection {
        self.section
    }
}

/// One tab and its pane tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTab {
    id: TabId,
    title: String,
    /// The name the user gave this tab, when they gave one.
    ///
    /// It replaces the automatic title on screen and nothing else: the target, the
    /// kind and the state keep coming from the session record, so two tabs with one
    /// name are still told apart by what they connect to. A file written before this
    /// field existed has no name here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_title: Option<String>,
    /// The colour that distinguishes this tab, when the user chose one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent: Option<TabAccent>,
    root: PaneNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_pane: Option<PaneId>,
}

impl WorkspaceTab {
    /// A tab. The title is trimmed.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::EmptyTitle`] when the title is blank.
    pub fn new(title: impl Into<String>, root: PaneNode) -> Result<Self, WorkspaceBuildError> {
        Self::with_id(TabId::new(), title, root)
    }

    /// A tab that keeps an id the workspace already uses.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::EmptyTitle`] when the title is blank.
    pub fn with_id(
        id: TabId,
        title: impl Into<String>,
        root: PaneNode,
    ) -> Result<Self, WorkspaceBuildError> {
        let title = title.into().trim().to_owned();
        if title.is_empty() {
            return Err(WorkspaceBuildError::EmptyTitle);
        }
        Ok(Self {
            id,
            title,
            custom_title: None,
            accent: None,
            root,
            active_pane: None,
        })
    }

    /// Stable id.
    #[must_use]
    pub fn id(&self) -> TabId {
        self.id
    }

    /// Tab title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The name the user gave this tab, if any.
    ///
    /// A blank name is not a name: it reads as "no override", so restoring the
    /// automatic title cannot leave an empty tab behind.
    #[must_use]
    pub fn custom_title(&self) -> Option<&str> {
        self.custom_title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
    }

    /// Names the tab, or returns it to its automatic title when given `None`.
    ///
    /// The name is trimmed and cut to [`MAX_TAB_NAME_CHARS`] (see
    /// [`tab_name_in_limits`]). Returns whether the stored name changed, so a caller
    /// only writes the snapshot when it did.
    pub fn set_custom_title(&mut self, title: Option<impl Into<String>>) -> bool {
        let next = title
            .map(Into::into)
            .map(|title| tab_name_in_limits(&title))
            .filter(|title| !title.is_empty());
        if self.custom_title == next {
            return false;
        }
        self.custom_title = next;
        true
    }

    /// The colour chosen for this tab, if any. Not a status.
    #[must_use]
    pub fn accent(&self) -> Option<TabAccent> {
        self.accent
    }

    /// Chooses the tab's distinguishing colour, or clears it.
    ///
    /// Returns whether the stored colour changed.
    pub fn set_accent(&mut self, accent: Option<TabAccent>) -> bool {
        if self.accent == accent {
            return false;
        }
        self.accent = accent;
        true
    }

    /// Pane tree.
    #[must_use]
    pub fn root(&self) -> &PaneNode {
        &self.root
    }

    /// The pane that was active, when one was.
    ///
    /// The id is not checked here. A stale id is reported by
    /// [`WorkspaceSnapshot::restore`] and does not discard the tab.
    #[must_use]
    pub fn active_pane(&self) -> Option<PaneId> {
        self.active_pane
    }

    /// Records the active pane. Passing an unknown id keeps the edit so it can be repaired.
    pub fn set_active_pane(&mut self, pane: Option<PaneId>) {
        self.active_pane = pane;
    }
}

/// Why a snapshot could not be built.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceBuildError {
    /// The title is empty or only whitespace.
    #[error(
        "a tab title cannot be empty; give the tab a name or remove it. Nothing was connected."
    )]
    EmptyTitle,
    /// The split would hide one of its children.
    #[error(
        "split ratio {value} is outside 1-9999; choose a share for the first pane. Nothing was connected."
    )]
    RatioOutOfRange {
        /// The rejected share.
        value: u16,
    },
    /// Two tabs use one id.
    #[error(
        "two tabs share the id {id}. Remove the duplicate. The workspace was not restored. Nothing was connected."
    )]
    DuplicateTab {
        /// The id that collided.
        id: TabId,
    },
    /// Two panes use one id.
    #[error(
        "two panes share the id {id}. Remove the duplicate. The workspace was not restored. Nothing was connected."
    )]
    DuplicatePane {
        /// The id that collided.
        id: PaneId,
    },
    /// Saved window bounds have zero width or height.
    #[error(
        "saved window size {width}x{height} is invalid; width and height must be positive. Nothing was connected."
    )]
    InvalidBounds {
        /// Rejected width.
        width: u32,
        /// Rejected height.
        height: u32,
    },
}

/// Persisted screen geometry for one window (device-local only, never synced).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWindowBounds {
    /// Left edge in logical pixels (may be negative on multi-monitor setups).
    pub x: i32,
    /// Top edge in logical pixels (may be negative on multi-monitor setups).
    pub y: i32,
    /// Width in logical pixels (must be positive).
    pub width: u32,
    /// Height in logical pixels (must be positive).
    pub height: u32,
    /// Whether the window was maximized.
    #[serde(default)]
    pub maximized: bool,
}

impl SavedWindowBounds {
    /// Builds validated window bounds.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::InvalidBounds`] when width or height is zero.
    pub const fn new(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        maximized: bool,
    ) -> Result<Self, WorkspaceBuildError> {
        if width == 0 || height == 0 {
            return Err(WorkspaceBuildError::InvalidBounds { width, height });
        }
        Ok(Self {
            x,
            y,
            width,
            height,
            maximized,
        })
    }

    /// Validates that width and height are non-zero.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::InvalidBounds`] when width or height is zero.
    pub const fn validate(self) -> Result<(), WorkspaceBuildError> {
        if self.width == 0 || self.height == 0 {
            return Err(WorkspaceBuildError::InvalidBounds {
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }
}

/// Saved layout and optional screen geometry for a single window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowWorkspace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bounds: Option<SavedWindowBounds>,
    tabs: Vec<WorkspaceTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_tab: Option<TabId>,
    panel: PanelConfig,
}

impl WindowWorkspace {
    /// Builds a validated window layout.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError`] when two tabs or two panes share an id, or a
    /// title is blank.
    pub fn new(tabs: Vec<WorkspaceTab>, panel: PanelConfig) -> Result<Self, WorkspaceBuildError> {
        let window = Self {
            bounds: None,
            tabs,
            active_tab: None,
            panel,
        };
        let mut seen_tabs = HashSet::new();
        let mut seen_panes = HashSet::new();
        window.validate_into(&mut seen_tabs, &mut seen_panes)?;
        Ok(window)
    }

    /// Attaches persisted window bounds.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::InvalidBounds`] when `bounds` has zero width or height.
    pub fn with_bounds(
        mut self,
        bounds: Option<SavedWindowBounds>,
    ) -> Result<Self, WorkspaceBuildError> {
        if let Some(bounds) = bounds {
            bounds.validate()?;
        }
        self.bounds = bounds;
        Ok(self)
    }

    /// Saved screen bounds for this window, when recorded.
    #[must_use]
    pub fn bounds(&self) -> Option<SavedWindowBounds> {
        self.bounds
    }

    /// Updates saved screen bounds for this window.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::InvalidBounds`] when `bounds` has zero width or height.
    pub fn set_bounds(
        &mut self,
        bounds: Option<SavedWindowBounds>,
    ) -> Result<(), WorkspaceBuildError> {
        if let Some(bounds) = bounds {
            bounds.validate()?;
        }
        self.bounds = bounds;
        Ok(())
    }

    /// Tabs in saved order.
    #[must_use]
    pub fn tabs(&self) -> &[WorkspaceTab] {
        &self.tabs
    }

    /// The tab that was active in this window, when one was.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Records the active tab. An unknown id is kept and reported on restore.
    pub fn set_active_tab(&mut self, tab: Option<TabId>) {
        self.active_tab = tab;
    }

    /// Context panel arrangement for this window.
    #[must_use]
    pub fn panel(&self) -> &PanelConfig {
        &self.panel
    }

    fn validate_into(
        &self,
        tabs: &mut HashSet<TabId>,
        panes: &mut HashSet<PaneId>,
    ) -> Result<(), WorkspaceBuildError> {
        if let Some(bounds) = self.bounds {
            bounds.validate()?;
        }
        for tab in &self.tabs {
            if tab.title.trim().is_empty() {
                return Err(WorkspaceBuildError::EmptyTitle);
            }
            if !tabs.insert(tab.id) {
                return Err(WorkspaceBuildError::DuplicateTab { id: tab.id });
            }
            collect_panes(&tab.root, panes)?;
        }
        Ok(())
    }

    fn restore_with(&self, host_exists: &mut impl FnMut(HostId) -> bool) -> RestoredWindow {
        let mut issues = Vec::new();
        let active_tab = match self.active_tab {
            Some(id) if self.tabs.iter().any(|tab| tab.id == id) => Some(id),
            Some(id) => {
                issues.push(WorkspaceIssue::DanglingActiveTab {
                    tab: id,
                    message: format!(
                        "The active tab {id} is not in this workspace. Choose one of the saved tabs. The other tabs were kept. Nothing was connected."
                    ),
                });
                None
            }
            None => None,
        };
        let tabs = self
            .tabs
            .iter()
            .map(|tab| restore_tab(tab, host_exists, &mut issues))
            .collect();
        RestoredWindow {
            bounds: self.bounds,
            tabs,
            active_tab,
            panel: self.panel.clone(),
            issues,
        }
    }
}

static EMPTY_PANEL: PanelConfig = PanelConfig {
    visible: false,
    section: PanelSection::None,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceV2Wire {
    version: u32,
    windows: Vec<WindowWorkspace>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceV1Wire {
    version: u32,
    tabs: Vec<WorkspaceTab>,
    #[serde(default)]
    active_tab: Option<TabId>,
    panel: PanelConfig,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WorkspaceWire {
    V2(WorkspaceV2Wire),
    V1(WorkspaceV1Wire),
}

/// A versioned workspace snapshot (v2 multi-window; losslessly loads v1 single-window).
///
/// The snapshot is the layout, optional device-local window bounds, and references.
/// It is not a set of processes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "WorkspaceWire")]
pub struct WorkspaceSnapshot {
    version: u32,
    windows: Vec<WindowWorkspace>,
}

impl Serialize for WorkspaceSnapshot {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct WorkspaceV2Ref<'a> {
            version: u32,
            windows: &'a [WindowWorkspace],
        }
        WorkspaceV2Ref {
            version: required_version(&self.windows),
            windows: &self.windows,
        }
        .serialize(serializer)
    }
}

impl TryFrom<WorkspaceWire> for WorkspaceSnapshot {
    type Error = String;

    fn try_from(wire: WorkspaceWire) -> Result<Self, Self::Error> {
        match wire {
            WorkspaceWire::V2(v2) => {
                if v2.version == WORKSPACE_V1_FORMAT_VERSION {
                    return Err(
                        "version 1 workspace snapshots do not use the multi-window format"
                            .to_owned(),
                    );
                }
                Ok(Self {
                    version: v2.version,
                    windows: v2.windows,
                })
            }
            WorkspaceWire::V1(v1) => {
                if v1.version >= WORKSPACE_V2_FORMAT_VERSION {
                    return Err(format!(
                        "version {} workspace snapshots must store windows under the \"windows\" field",
                        v1.version
                    ));
                }
                Ok(Self {
                    version: v1.version,
                    windows: vec![WindowWorkspace {
                        bounds: None,
                        tabs: v1.tabs,
                        active_tab: v1.active_tab,
                        panel: v1.panel,
                    }],
                })
            }
        }
    }
}

impl Default for WorkspaceSnapshot {
    fn default() -> Self {
        Self {
            version: WORKSPACE_V2_FORMAT_VERSION,
            windows: Vec::new(),
        }
    }
}

/// The format version a snapshot of `windows` is written in (R6).
///
/// The newest one only when a pane needs it, so a layout an earlier build can read
/// is still written the way that build wrote it.
fn required_version(windows: &[WindowWorkspace]) -> u32 {
    let newest = windows
        .iter()
        .any(|window| window.tabs.iter().any(|tab| tab.root.needs_newest_format()));
    if newest {
        WORKSPACE_FORMAT_VERSION
    } else {
        WORKSPACE_V2_FORMAT_VERSION
    }
}

impl WorkspaceSnapshot {
    /// A single-window snapshot at the current format version.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError`] when two tabs or two panes share an id, or a
    /// title is blank.
    pub fn new(tabs: Vec<WorkspaceTab>, panel: PanelConfig) -> Result<Self, WorkspaceBuildError> {
        let window = WindowWorkspace::new(tabs, panel)?;
        Self::from_windows(vec![window])
    }

    /// A multi-window snapshot at the current format version.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError`] when any two tabs or two panes across all windows
    /// share an id, a title is blank, or any window bounds are invalid.
    pub fn from_windows(windows: Vec<WindowWorkspace>) -> Result<Self, WorkspaceBuildError> {
        let snapshot = Self {
            version: required_version(&windows),
            windows,
        };
        snapshot.validate_shape()?;
        Ok(snapshot)
    }

    /// Format version this snapshot was built with or loaded from.
    ///
    /// A built snapshot has the version it is written in: the newest format when a
    /// pane needs it, else v2 (R6).
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// All windows in saved order.
    #[must_use]
    pub fn windows(&self) -> &[WindowWorkspace] {
        &self.windows
    }

    /// Primary window's saved bounds, when present.
    #[must_use]
    pub fn bounds(&self) -> Option<SavedWindowBounds> {
        self.windows.first().and_then(WindowWorkspace::bounds)
    }

    /// Sets the primary window's saved bounds.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceBuildError::InvalidBounds`] when `bounds` has zero width or height.
    pub fn set_bounds(
        &mut self,
        bounds: Option<SavedWindowBounds>,
    ) -> Result<(), WorkspaceBuildError> {
        if let Some(bounds) = bounds {
            bounds.validate()?;
        }
        if self.windows.is_empty() && bounds.is_some() {
            self.windows.push(WindowWorkspace::default());
        }
        if let Some(window) = self.windows.first_mut() {
            window.bounds = bounds;
        }
        Ok(())
    }

    /// Primary window's tabs in saved order.
    #[must_use]
    pub fn tabs(&self) -> &[WorkspaceTab] {
        self.windows
            .first()
            .map_or(&[], |window| window.tabs.as_slice())
    }

    /// Primary window's active tab, when one was saved.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.windows.first().and_then(WindowWorkspace::active_tab)
    }

    /// Records the primary window's active tab. An unknown id is kept and reported on restore.
    pub fn set_active_tab(&mut self, tab: Option<TabId>) {
        if self.windows.is_empty() && tab.is_some() {
            self.windows.push(WindowWorkspace::default());
        }
        if let Some(window) = self.windows.first_mut() {
            window.active_tab = tab;
        }
    }

    /// Primary window's context panel arrangement.
    #[must_use]
    pub fn panel(&self) -> &PanelConfig {
        self.windows
            .first()
            .map_or(&EMPTY_PANEL, |window| &window.panel)
    }

    /// Checks the document structure.
    ///
    /// Accepts both v1 (single-window) and v2 (multi-window) snapshots. A missing
    /// host, or an active tab or pane that is not in the tree, is not structural
    /// damage; those are reported by [`Self::restore`] so the rest of the workspace
    /// stays usable.
    ///
    /// # Errors
    ///
    /// Returns the reason the document cannot be read: an unsupported version, an
    /// empty title, invalid bounds, or a repeated tab or pane id across windows.
    pub fn validate(&self) -> Result<(), String> {
        if !(WORKSPACE_V1_FORMAT_VERSION..=WORKSPACE_FORMAT_VERSION).contains(&self.version) {
            return Err(format!(
                "format version {} is not supported by this build (supports {WORKSPACE_V1_FORMAT_VERSION}..={WORKSPACE_FORMAT_VERSION}). The snapshot was not restored and nothing was connected.",
                self.version
            ));
        }
        self.validate_shape().map_err(|error| error.to_string())
    }

    fn validate_shape(&self) -> Result<(), WorkspaceBuildError> {
        let mut tabs = HashSet::new();
        let mut panes = HashSet::new();
        for window in &self.windows {
            window.validate_into(&mut tabs, &mut panes)?;
        }
        Ok(())
    }

    /// Builds the pending workspace described by this snapshot.
    ///
    /// `host_exists` is only asked whether a host id is still saved. The function
    /// does not receive credentials, commands or a network, and every pane it
    /// returns is waiting rather than connected.
    #[must_use]
    pub fn restore(&self, mut host_exists: impl FnMut(HostId) -> bool) -> RestoredWorkspace {
        let windows: Vec<RestoredWindow> = self
            .windows
            .iter()
            .map(|window| window.restore_with(&mut host_exists))
            .collect();
        let issues: Vec<WorkspaceIssue> = windows
            .iter()
            .flat_map(|window| window.issues.iter().cloned())
            .collect();
        RestoredWorkspace { windows, issues }
    }
}

fn collect_panes(node: &PaneNode, panes: &mut HashSet<PaneId>) -> Result<(), WorkspaceBuildError> {
    match node {
        PaneNode::Leaf { pane } => {
            if !panes.insert(pane.id) {
                return Err(WorkspaceBuildError::DuplicatePane { id: pane.id });
            }
            Ok(())
        }
        PaneNode::Split { first, second, .. } => {
            collect_panes(first, panes)?;
            collect_panes(second, panes)
        }
    }
}

fn restore_tab(
    tab: &WorkspaceTab,
    host_exists: &mut impl FnMut(HostId) -> bool,
    issues: &mut Vec<WorkspaceIssue>,
) -> RestoredTab {
    let active_pane = match tab.active_pane {
        Some(id) if tab.root.contains(id) => Some(id),
        Some(id) => {
            issues.push(WorkspaceIssue::DanglingActivePane {
                tab: tab.id,
                pane: id,
                message: format!(
                    "The active pane {id} is not on tab \"{}\". Choose a pane in that tab. The layout was kept. Nothing was connected.",
                    tab.title
                ),
            });
            None
        }
        None => None,
    };
    RestoredTab {
        id: tab.id,
        title: tab.title.clone(),
        custom_title: tab.custom_title().map(str::to_owned),
        accent: tab.accent(),
        root: restore_node(&tab.root, tab, host_exists, issues),
        active_pane,
    }
}

fn restore_node(
    node: &PaneNode,
    tab: &WorkspaceTab,
    host_exists: &mut impl FnMut(HostId) -> bool,
    issues: &mut Vec<WorkspaceIssue>,
) -> RestoredNode {
    match node {
        PaneNode::Leaf { pane } => {
            let connection = match &pane.target {
                PaneTarget::Local { shell, profile } => PendingConnection::Local {
                    shell: non_blank(shell.clone()),
                    profile: non_blank(profile.clone()),
                },
                PaneTarget::Remote { host } => {
                    note_missing_connection(pane.id, *host, tab, host_exists, issues);
                    PendingConnection::Remote { host: *host }
                }
                PaneTarget::Rdp { host } => {
                    note_missing_connection(pane.id, *host, tab, host_exists, issues);
                    PendingConnection::Rdp { host: *host }
                }
                PaneTarget::Vnc { host } => {
                    note_missing_connection(pane.id, *host, tab, host_exists, issues);
                    PendingConnection::Vnc { host: *host }
                }
                PaneTarget::Serial { host } => {
                    note_missing_connection(pane.id, *host, tab, host_exists, issues);
                    PendingConnection::Serial { host: *host }
                }
                PaneTarget::Telnet { host } => {
                    note_missing_connection(pane.id, *host, tab, host_exists, issues);
                    PendingConnection::Telnet { host: *host }
                }
            };
            RestoredNode::Leaf(PendingPane {
                id: pane.id,
                mode: pane.mode,
                connection,
            })
        }
        PaneNode::Split {
            axis,
            ratio,
            first,
            second,
        } => RestoredNode::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(restore_node(first, tab, host_exists, issues)),
            second: Box::new(restore_node(second, tab, host_exists, issues)),
        },
    }
}

/// Notes one restored pane whose saved connection is gone.
///
/// The pane stays in the tree: a missing record is a problem the user can fix, not a
/// reason to drop half of a workspace. Nothing is connected either way.
fn note_missing_connection(
    pane: PaneId,
    host: HostId,
    tab: &WorkspaceTab,
    host_exists: &mut impl FnMut(HostId) -> bool,
    issues: &mut Vec<WorkspaceIssue>,
) {
    if host_exists(host) {
        return;
    }
    issues.push(WorkspaceIssue::MissingHost {
        tab: tab.id,
        pane,
        host,
        message: format!(
            "Pane {pane} on tab \"{}\" references host {host}, which is not saved. Fix the host or remove the pane. Nothing was connected.",
            tab.title
        ),
    });
}

/// A problem that belongs to one tab or pane. The snapshot is otherwise intact.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceIssue {
    /// A remote pane names a host that is not saved.
    #[error("{message}")]
    MissingHost {
        /// The tab the pane is on.
        tab: TabId,
        /// The pane that needs a host.
        pane: PaneId,
        /// The host id that is not saved.
        host: HostId,
        /// What to do next.
        message: String,
    },
    /// The active tab id is not in the snapshot.
    #[error("{message}")]
    DanglingActiveTab {
        /// The id that was stored.
        tab: TabId,
        /// What to do next.
        message: String,
    },
    /// The active pane id is not in its tab.
    #[error("{message}")]
    DanglingActivePane {
        /// The tab whose selection is stale.
        tab: TabId,
        /// The id that was stored.
        pane: PaneId,
        /// What to do next.
        message: String,
    },
}

impl WorkspaceIssue {
    /// The explanation a person can act on.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::MissingHost { message, .. }
            | Self::DanglingActiveTab { message, .. }
            | Self::DanglingActivePane { message, .. } => message,
        }
    }
}

/// One restored window. Every connection is still waiting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredWindow {
    bounds: Option<SavedWindowBounds>,
    tabs: Vec<RestoredTab>,
    active_tab: Option<TabId>,
    panel: PanelConfig,
    issues: Vec<WorkspaceIssue>,
}

impl RestoredWindow {
    /// Saved window geometry, when recorded.
    #[must_use]
    pub fn bounds(&self) -> Option<SavedWindowBounds> {
        self.bounds
    }

    /// Restored tabs in this window.
    #[must_use]
    pub fn tabs(&self) -> &[RestoredTab] {
        &self.tabs
    }

    /// Active tab in this window, or `None` when none was saved or the saved id is gone.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Panel arrangement for this window. Showing it does not start a task.
    #[must_use]
    pub fn panel(&self) -> &PanelConfig {
        &self.panel
    }

    /// Local problems in this window. Empty when every reference resolved.
    #[must_use]
    pub fn issues(&self) -> &[WorkspaceIssue] {
        &self.issues
    }

    /// Every pane in this window.
    #[must_use]
    pub fn panes(&self) -> Vec<&PendingPane> {
        let mut out = Vec::new();
        for tab in &self.tabs {
            collect_pending(&tab.root, &mut out);
        }
        out
    }
}

/// The workspace restore produced across one or more windows. Every connection is still waiting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredWorkspace {
    windows: Vec<RestoredWindow>,
    issues: Vec<WorkspaceIssue>,
}

impl RestoredWorkspace {
    /// All restored windows in saved order.
    #[must_use]
    pub fn windows(&self) -> &[RestoredWindow] {
        &self.windows
    }

    /// Primary window's saved bounds, when present.
    #[must_use]
    pub fn bounds(&self) -> Option<SavedWindowBounds> {
        self.windows.first().and_then(RestoredWindow::bounds)
    }

    /// Primary window's restored tabs.
    #[must_use]
    pub fn tabs(&self) -> &[RestoredTab] {
        self.windows
            .first()
            .map_or(&[], |window| window.tabs.as_slice())
    }

    /// Primary window's active tab, or `None` when none was saved or the saved id is gone.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.windows.first().and_then(RestoredWindow::active_tab)
    }

    /// Primary window's panel arrangement. Showing it does not start a task.
    #[must_use]
    pub fn panel(&self) -> &PanelConfig {
        self.windows
            .first()
            .map_or(&EMPTY_PANEL, |window| &window.panel)
    }

    /// Local problems across all windows. Empty when every reference resolved.
    #[must_use]
    pub fn issues(&self) -> &[WorkspaceIssue] {
        &self.issues
    }

    /// Every pane across all windows, so a caller can see that none of them has been started.
    #[must_use]
    pub fn panes(&self) -> Vec<&PendingPane> {
        let mut out = Vec::new();
        for window in &self.windows {
            for tab in &window.tabs {
                collect_pending(&tab.root, &mut out);
            }
        }
        out
    }
}

fn collect_pending<'a>(node: &'a RestoredNode, out: &mut Vec<&'a PendingPane>) {
    match node {
        RestoredNode::Leaf(pane) => out.push(pane),
        RestoredNode::Split { first, second, .. } => {
            collect_pending(first, out);
            collect_pending(second, out);
        }
    }
}

/// A restored tab. Its panes are pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredTab {
    id: TabId,
    title: String,
    custom_title: Option<String>,
    accent: Option<TabAccent>,
    root: RestoredNode,
    active_pane: Option<PaneId>,
}

impl RestoredTab {
    /// Stable id.
    #[must_use]
    pub fn id(&self) -> TabId {
        self.id
    }

    /// Tab title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The name the tab was given, when it had one.
    ///
    /// Restoring it is not a connection: it is the label the next frame draws, and
    /// every pane behind it is still waiting for the user.
    #[must_use]
    pub fn custom_title(&self) -> Option<&str> {
        self.custom_title.as_deref()
    }

    /// The colour the tab was given, when it had one.
    #[must_use]
    pub fn accent(&self) -> Option<TabAccent> {
        self.accent
    }

    /// Restored pane tree.
    #[must_use]
    pub fn root(&self) -> &RestoredNode {
        &self.root
    }

    /// Active pane, or `None` when the saved id is not in the tree.
    #[must_use]
    pub fn active_pane(&self) -> Option<PaneId> {
        self.active_pane
    }
}

/// A restored pane tree. Splits keep their ratio; leaves are not running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoredNode {
    /// A pending pane.
    Leaf(PendingPane),
    /// Two pending subtrees.
    Split {
        /// Which way the children are arranged.
        axis: SplitAxis,
        /// Share of the first child.
        ratio: SplitRatio,
        /// The first child.
        first: Box<RestoredNode>,
        /// The second child.
        second: Box<RestoredNode>,
    },
}

/// A pane that has been restored and not started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPane {
    id: PaneId,
    mode: TerminalMode,
    connection: PendingConnection,
}

impl PendingPane {
    /// Stable id.
    #[must_use]
    pub fn id(&self) -> PaneId {
        self.id
    }

    /// Terminal presentation.
    #[must_use]
    pub fn mode(&self) -> TerminalMode {
        self.mode
    }

    /// What the user would still have to start.
    #[must_use]
    pub fn connection(&self) -> &PendingConnection {
        &self.connection
    }
}

/// A connection restore is willing to describe.
///
/// There is no connected variant. Adding one would be a different operation from
/// restore, and it would have to be started by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingConnection {
    /// A local shell that has not been spawned.
    Local {
        /// Shell executable, or `None` for the platform default.
        shell: Option<String>,
        /// The shell profile the pane was started from, when it named one (R6).
        profile: Option<String>,
    },
    /// A remote host that has not been dialed.
    Remote {
        /// The host the pane belongs to, even when that host is no longer saved.
        host: HostId,
    },
    /// A saved RDP connection that has not been dialed (R18).
    Rdp {
        /// The saved connection the pane belongs to, even when it is no longer saved.
        host: HostId,
    },
    /// A saved VNC connection that has not been dialed (R18).
    Vnc {
        /// The saved connection the pane belongs to, even when it is no longer saved.
        host: HostId,
    },
    /// A saved serial connection whose device has not been opened (R21).
    Serial {
        /// The saved connection the pane belongs to, even when it is no longer saved.
        host: HostId,
    },
    /// A saved Telnet connection that has not been dialed (R6).
    Telnet {
        /// The saved connection the pane belongs to, even when it is no longer saved.
        host: HostId,
    },
}

impl PendingConnection {
    /// Whether a process or a network connection exists for this pane.
    ///
    /// Always `false`. Restore does not start one.
    #[must_use]
    pub const fn is_started(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_title_is_cleaned_folded_and_bounded() {
        assert_eq!(
            program_title_in_limits("✳ Claude Code").as_deref(),
            Some("✳ Claude Code")
        );
        // Controls become spaces and whitespace runs fold into one.
        assert_eq!(
            program_title_in_limits("  vim\x1b[31m\t\n main.rs\u{7f}\u{9b} ").as_deref(),
            Some("vim [31m main.rs")
        );
        // Bidi and zero-width characters are dropped; the joiner stays.
        assert_eq!(
            program_title_in_limits("a\u{202E}gpj.exe\u{2066}\u{200B}\u{FEFF}\u{061C}\u{200F}b")
                .as_deref(),
            Some("agpj.exeb")
        );
        assert_eq!(
            program_title_in_limits("👩\u{200D}💻").as_deref(),
            Some("👩\u{200D}💻")
        );
        // Nothing visible left is no title.
        assert_eq!(program_title_in_limits(""), None);
        assert_eq!(program_title_in_limits(" \t\u{200B}\u{202E}\x07 "), None);
        assert_eq!(program_title_in_limits("\u{200D}\u{200D}"), None);
        // Cut to the limit, by characters, without a trailing space.
        let long = "题".repeat(MAX_PROGRAM_TITLE_CHARS + 20);
        assert_eq!(
            program_title_in_limits(&long).map(|t| t.chars().count()),
            Some(MAX_PROGRAM_TITLE_CHARS)
        );
        let edge = format!("{} b", "a".repeat(MAX_PROGRAM_TITLE_CHARS - 1));
        let cut = program_title_in_limits(&edge).expect("visible");
        assert_eq!(cut, "a".repeat(MAX_PROGRAM_TITLE_CHARS - 1));
    }

    /// Every format character (Cf) apart from the joiner, and every blank
    /// lookalike the cleaner knows.
    const INVISIBLE: &[char] = &[
        '\u{00AD}',
        '\u{0600}',
        '\u{0603}',
        '\u{0605}',
        '\u{061C}',
        '\u{06DD}',
        '\u{070F}',
        '\u{0890}',
        '\u{0891}',
        '\u{08E2}',
        '\u{180E}',
        '\u{200B}',
        '\u{200C}',
        '\u{200E}',
        '\u{200F}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{2061}',
        '\u{2064}',
        '\u{2066}',
        '\u{2069}',
        '\u{206A}',
        '\u{206F}',
        '\u{FEFF}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{110BD}',
        '\u{110CD}',
        '\u{13430}',
        '\u{1343F}',
        '\u{1BCA0}',
        '\u{1BCA3}',
        '\u{1D173}',
        '\u{1D17A}',
        '\u{E0001}',
        '\u{E0020}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{3164}',
        '\u{115F}',
        '\u{1160}',
        '\u{FFA0}',
        '\u{2800}',
        '\u{034F}',
    ];

    #[test]
    fn a_title_of_only_invisible_characters_is_no_title() {
        for &c in INVISIBLE {
            let alone = c.to_string();
            assert_eq!(
                program_title_in_limits(&alone),
                None,
                "U+{:04X} alone must not make a title",
                u32::from(c)
            );
            let padded = format!(" {c}\u{200D}{c} ");
            assert_eq!(
                program_title_in_limits(&padded),
                None,
                "U+{:04X} with a joiner must not make a title",
                u32::from(c)
            );
        }
        let all: String = INVISIBLE.iter().collect();
        assert_eq!(program_title_in_limits(&all), None);
    }

    #[test]
    fn invisible_characters_are_dropped_from_a_visible_title() {
        for &c in INVISIBLE {
            assert_eq!(
                program_title_in_limits(&format!("v{c}im")).as_deref(),
                Some("vim"),
                "U+{:04X} must be dropped",
                u32::from(c)
            );
        }
        // A tag sequence (flag of England) loses its tags but keeps the flag.
        assert_eq!(
            program_title_in_limits(
                "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F} x"
            )
            .as_deref(),
            Some("\u{1F3F4} x")
        );
        // Neighbours of the dropped ranges stay.
        assert_eq!(
            program_title_in_limits("\u{0606}\u{2070}\u{FFFC}").as_deref(),
            Some("\u{0606}\u{2070}\u{FFFC}")
        );
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_and_a_serial_pane_restore_as_pending_and_start_nothing() {
        let rdp = HostId::new();
        let vnc = HostId::new();
        let serial = HostId::new();
        let left = PaneNode::leaf(PaneTarget::rdp(rdp), TerminalMode::Integrated);
        let middle = PaneNode::split(
            SplitAxis::LeftRight,
            5000,
            PaneNode::leaf(PaneTarget::vnc(vnc), TerminalMode::Integrated),
            PaneNode::leaf(PaneTarget::serial(serial), TerminalMode::Classic),
        )
        .expect("ratio");
        let root = PaneNode::split(SplitAxis::TopBottom, 5000, left, middle).expect("ratio");
        let tab = WorkspaceTab::new("Desktops", root).expect("title");
        let snapshot =
            WorkspaceSnapshot::new(vec![tab], PanelConfig::new(true, PanelSection::Forwards))
                .expect("snapshot");

        let restored = snapshot.restore(|_| true);
        let panes = restored.panes();
        assert_eq!(panes.len(), 3);
        assert!(
            panes.iter().all(|pane| !pane.connection().is_started()),
            "restoring a snapshot never dials a desktop or opens a device"
        );
        assert_eq!(
            panes
                .iter()
                .map(|pane| pane.connection().clone())
                .collect::<Vec<_>>(),
            vec![
                PendingConnection::Rdp { host: rdp },
                PendingConnection::Vnc { host: vnc },
                PendingConnection::Serial { host: serial },
            ],
            "each pane keeps its protocol and its saved connection"
        );
        assert!(
            restored.issues().is_empty(),
            "a saved connection is not a missing one: {:?}",
            restored.issues()
        );
        assert_eq!(
            restored.panel().section(),
            PanelSection::Forwards,
            "the rest of the shell is restored as it was"
        );
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_pane_whose_connection_is_gone_stays_and_is_reported() {
        let saved = HostId::new();
        let gone = HostId::new();
        let root = PaneNode::split(
            SplitAxis::LeftRight,
            5000,
            PaneNode::leaf(PaneTarget::rdp(saved), TerminalMode::Integrated),
            PaneNode::leaf(PaneTarget::serial(gone), TerminalMode::Classic),
        )
        .expect("ratio");
        let tab = WorkspaceTab::new("Desktops", root).expect("title");
        let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");

        let restored = snapshot.restore(|id| id == saved);
        assert_eq!(restored.panes().len(), 2, "the pane is kept, not dropped");
        assert_eq!(
            restored.issues().len(),
            1,
            "only the connection that is gone is reported"
        );
        assert!(restored.issues().iter().any(|issue| matches!(
            issue,
            WorkspaceIssue::MissingHost { host, .. } if *host == gone
        )));
    }

    #[test]
    fn the_new_panes_are_tagged_in_the_snapshot_by_their_protocol() {
        let root = PaneNode::split(
            SplitAxis::LeftRight,
            5000,
            PaneNode::leaf(PaneTarget::rdp(HostId::new()), TerminalMode::Integrated),
            PaneNode::leaf(PaneTarget::serial(HostId::new()), TerminalMode::Classic),
        )
        .expect("ratio");
        let tab = WorkspaceTab::new("Desktops", root).expect("title");
        let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
        let text = serde_json::to_string(&snapshot).expect("the snapshot encodes");
        assert!(text.contains("\"kind\":\"rdp\""), "{text}");
        assert!(text.contains("\"kind\":\"serial\""), "{text}");

        let decoded: WorkspaceSnapshot = serde_json::from_str(&text).expect("the snapshot decodes");
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn restore_keeps_a_missing_host_local_and_starts_nothing() {
        let saved = HostId::new();
        let gone = HostId::new();
        let local = PaneNode::leaf(
            PaneTarget::local(Some("  pwsh  ".to_owned())),
            TerminalMode::Classic,
        );
        let remote = PaneNode::leaf(PaneTarget::remote(saved), TerminalMode::Integrated);
        let broken = PaneNode::leaf(PaneTarget::remote(gone), TerminalMode::Classic);
        let right = PaneNode::split(SplitAxis::TopBottom, 2500, remote, broken).expect("ratio");
        let root = PaneNode::split(SplitAxis::LeftRight, 5000, local, right).expect("ratio");
        let mut tab = WorkspaceTab::new("Servers", root).expect("title");
        let stale = PaneId::new();
        tab.set_active_pane(Some(stale));
        let mut snapshot =
            WorkspaceSnapshot::new(vec![tab], PanelConfig::new(true, PanelSection::Forwards))
                .expect("snapshot");
        let dangling_tab = TabId::new();
        snapshot.set_active_tab(Some(dangling_tab));

        let restored = snapshot.restore(|id| id == saved);
        assert_eq!(restored.panel().section(), PanelSection::Forwards);
        assert!(restored.panel().visible());
        assert!(restored.active_tab().is_none());
        assert_eq!(restored.tabs().len(), 1);
        assert!(restored.tabs()[0].active_pane().is_none());
        let panes = restored.panes();
        assert_eq!(panes.len(), 3);
        assert!(panes.iter().all(|pane| !pane.connection().is_started()));
        assert!(panes.iter().any(|pane| matches!(
            pane.connection(),
            PendingConnection::Local { shell: Some(shell), profile: None } if shell == "pwsh"
        )));
        assert!(restored.issues().iter().any(|issue| matches!(
            issue,
            WorkspaceIssue::MissingHost { host, .. } if *host == gone
        )));
        assert!(restored.issues().iter().any(|issue| matches!(
            issue,
            WorkspaceIssue::DanglingActiveTab { tab, .. } if *tab == dangling_tab
        )));
        assert!(restored.issues().iter().any(|issue| matches!(
            issue,
            WorkspaceIssue::DanglingActivePane { pane, .. } if *pane == stale
        )));
        let secret = "hunter2-workspace";
        let rendered = format!("{restored:?}");
        assert!(!rendered.contains(secret));
        for issue in restored.issues() {
            assert!(issue.message().contains("Nothing was connected"));
            assert!(!issue.message().contains(secret));
        }
    }

    #[test]
    fn an_extreme_ratio_and_a_blank_title_are_refused() {
        assert!(matches!(
            SplitRatio::new(0),
            Err(WorkspaceBuildError::RatioOutOfRange { value: 0 })
        ));
        assert!(matches!(
            PaneNode::split(
                SplitAxis::LeftRight,
                10_000,
                PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic),
                PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic),
            ),
            Err(WorkspaceBuildError::RatioOutOfRange { value: 10_000 })
        ));
        assert!(matches!(
            WorkspaceTab::new(
                "   ",
                PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic)
            ),
            Err(WorkspaceBuildError::EmptyTitle)
        ));
    }

    fn leaf() -> PaneNode {
        PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic)
    }

    #[test]
    fn a_tab_name_replaces_only_the_title_and_restores_to_the_automatic_one() {
        let mut tab = WorkspaceTab::new("pwsh", leaf()).expect("title");
        assert_eq!(tab.custom_title(), None);
        assert_eq!(tab.title(), "pwsh", "the automatic title is unchanged");

        assert!(tab.set_custom_title(Some("  deploy box  ")));
        assert_eq!(tab.custom_title(), Some("deploy box"));
        assert_eq!(tab.title(), "pwsh", "the automatic title is still there");

        // Restoring the automatic title clears the override and nothing else.
        assert!(tab.set_custom_title(Option::<String>::None));
        assert_eq!(tab.custom_title(), None);
        assert_eq!(tab.title(), "pwsh");

        // Blank is not a name; setting it again changes nothing.
        assert!(!tab.set_custom_title(Some("   ")));
        assert_eq!(tab.custom_title(), None);
        assert!(!tab.set_custom_title(Option::<String>::None));

        let long = "名".repeat(MAX_TAB_NAME_CHARS + 10);
        assert!(tab.set_custom_title(Some(long.clone())));
        assert_eq!(
            tab.custom_title().map(|title| title.chars().count()),
            Some(MAX_TAB_NAME_CHARS)
        );
        // The rule is one function, so the name a dialog shows as kept is exactly the
        // name the tab stored.
        assert_eq!(
            tab.custom_title(),
            Some(tab_name_in_limits(&long).as_str()),
            "the stored name is the one tab_name_in_limits gives"
        );
        assert_eq!(
            tab_name_in_limits("  deploy box  "),
            "deploy box",
            "and it trims the same way"
        );
    }

    #[test]
    fn a_tab_accent_is_a_closed_set_that_never_touches_the_title() {
        let mut tab = WorkspaceTab::new("work", leaf()).expect("title");
        assert_eq!(tab.accent(), None);
        assert!(tab.set_accent(Some(TabAccent::Teal)));
        assert_eq!(tab.accent(), Some(TabAccent::Teal));
        assert!(!tab.set_accent(Some(TabAccent::Teal)));
        assert_eq!(tab.title(), "work");
        assert!(tab.set_accent(None));
        assert_eq!(tab.accent(), None);
        assert_eq!(TabAccent::ALL.len(), 6);
        assert_eq!(TabAccent::Clay.next(), TabAccent::Iris, "the picker wraps");
        let mut seen = TabAccent::ALL.to_vec();
        seen.sort_by_key(|accent| format!("{accent:?}"));
        seen.dedup();
        assert_eq!(seen.len(), 6, "every colour is distinct");
    }

    #[test]
    fn a_snapshot_keeps_the_names_and_colours_and_a_older_file_still_loads() {
        let mut tab = WorkspaceTab::new("Servers", leaf()).expect("title");
        tab.set_custom_title(Some("production".to_owned()));
        tab.set_accent(Some(TabAccent::Orchid));
        let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
        let json = serde_json::to_string(&snapshot).expect("json");
        assert!(json.contains("\"custom_title\":\"production\""), "{json}");
        assert!(json.contains("\"accent\":\"orchid\""), "{json}");
        let loaded: WorkspaceSnapshot = serde_json::from_str(&json).expect("round trip");
        assert_eq!(loaded, snapshot);

        let restored = loaded.restore(|_| true);
        assert_eq!(restored.tabs()[0].custom_title(), Some("production"));
        assert_eq!(restored.tabs()[0].accent(), Some(TabAccent::Orchid));

        // A v1 file written before multi-window and before custom_title/accent still loads losslessly.
        let older = serde_json::json!({
            "version": WORKSPACE_V1_FORMAT_VERSION,
            "tabs": [{
                "id": TabId::new().to_string(),
                "title": "Work",
                "root": {
                    "node": "leaf",
                    "pane": {
                        "id": PaneId::new().to_string(),
                        "mode": "classic",
                        "target": {"kind": "local"},
                    },
                },
            }],
            "panel": {"visible": false, "section": "none"},
        });
        let loaded: WorkspaceSnapshot = serde_json::from_value(older).expect("old file");
        assert_eq!(loaded.version(), WORKSPACE_V1_FORMAT_VERSION);
        assert!(loaded.validate().is_ok());
        assert_eq!(loaded.windows().len(), 1);
        assert_eq!(loaded.bounds(), None);
        assert_eq!(loaded.tabs()[0].custom_title(), None);
        assert_eq!(loaded.tabs()[0].accent(), None);
        assert_eq!(loaded.tabs()[0].title(), "Work");
        let restored = loaded.restore(|_| true);
        assert_eq!(restored.windows().len(), 1);
        assert_eq!(restored.tabs()[0].title(), "Work");
        assert_eq!(restored.tabs()[0].custom_title(), None);
        assert!(!restored.panes()[0].connection().is_started());
    }

    #[test]
    fn v2_multi_window_snapshot_persists_bounds_and_rejects_cross_window_duplicates() {
        let host = HostId::new();
        let tab1 = WorkspaceTab::new("Primary", leaf()).expect("title");
        let tab1_id = tab1.id();
        let tab2 = WorkspaceTab::new(
            "Secondary",
            PaneNode::leaf(PaneTarget::remote(host), TerminalMode::Integrated),
        )
        .expect("title");
        let tab2_id = tab2.id();

        let mut w1 = WindowWorkspace::new(vec![tab1.clone()], PanelConfig::default())
            .expect("w1")
            .with_bounds(Some(
                SavedWindowBounds::new(-120, 40, 1280, 800, false).expect("bounds"),
            ))
            .expect("bounds");
        w1.set_active_tab(Some(tab1_id));

        let mut w2 = WindowWorkspace::new(vec![tab2], PanelConfig::new(true, PanelSection::Files))
            .expect("w2")
            .with_bounds(Some(
                SavedWindowBounds::new(1440, 0, 1920, 1080, true).expect("bounds"),
            ))
            .expect("bounds");
        w2.set_active_tab(Some(tab2_id));

        let snapshot = WorkspaceSnapshot::from_windows(vec![w1.clone(), w2.clone()]).expect("v2");
        assert_eq!(snapshot.version(), WORKSPACE_V2_FORMAT_VERSION);
        assert!(snapshot.validate().is_ok());
        assert_eq!(snapshot.windows().len(), 2);

        let json = serde_json::to_string(&snapshot).expect("json");
        assert!(json.contains("\"version\":2"), "{json}");
        assert!(json.contains("\"windows\""), "{json}");
        assert!(json.contains("\"maximized\":true"), "{json}");

        let reloaded: WorkspaceSnapshot = serde_json::from_str(&json).expect("reload");
        assert_eq!(reloaded, snapshot);

        let restored = reloaded.restore(|id| id == host);
        assert_eq!(restored.windows().len(), 2);
        assert_eq!(restored.windows()[0].bounds().expect("b1").x, -120);
        assert!(restored.windows()[1].bounds().expect("b2").maximized);
        assert_eq!(restored.windows()[1].panel().section(), PanelSection::Files);
        assert_eq!(restored.panes().len(), 2);
        assert!(restored.issues().is_empty());

        // Duplicate tab across two windows is refused.
        let dup_w2 = WindowWorkspace::new(vec![tab1], PanelConfig::default()).expect("w");
        assert!(matches!(
            WorkspaceSnapshot::from_windows(vec![w1, dup_w2]),
            Err(WorkspaceBuildError::DuplicateTab { id }) if id == tab1_id
        ));

        // Zero-dimension bounds are refused.
        assert!(matches!(
            SavedWindowBounds::new(0, 0, 0, 480, false),
            Err(WorkspaceBuildError::InvalidBounds {
                width: 0,
                height: 480,
            })
        ));
    }

    /// The version gate of a build that reads up to `supported`, as the store of
    /// every build applies it before decoding anything: a newer file is refused as a
    /// newer file, and nothing is decoded or written.
    fn readable_by(json: &str, supported: u32) -> bool {
        let value: serde_json::Value = serde_json::from_str(json).expect("json");
        let version = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .expect("a version");
        version <= u64::from(supported)
    }

    /// The local pane target of the builds that wrote v2: no profile, and nothing it
    /// does not know.
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum V2LocalTarget {
        Local {
            #[serde(default)]
            #[allow(dead_code)]
            shell: Option<String>,
        },
    }

    fn two_distributions() -> (WorkspaceTab, PaneId, PaneId) {
        let ubuntu = PaneNode::leaf(
            PaneTarget::local_profile(Some("wsl.exe".to_owned()), Some("Ubuntu (WSL)".to_owned())),
            TerminalMode::Classic,
        );
        let debian = PaneNode::leaf(
            PaneTarget::local_profile(Some("wsl.exe".to_owned()), Some("Debian (WSL)".to_owned())),
            TerminalMode::Classic,
        );
        let ids = |node: &PaneNode| match node {
            PaneNode::Leaf { pane } => pane.id(),
            PaneNode::Split { .. } => unreachable!("a leaf"),
        };
        let (first, second) = (ids(&ubuntu), ids(&debian));
        let root = PaneNode::split(SplitAxis::LeftRight, 5000, ubuntu, debian).expect("ratio");
        (
            WorkspaceTab::new("Ubuntu (WSL)", root).expect("title"),
            first,
            second,
        )
    }

    /// A local pane that names its shell profile is written in the newest format, and
    /// restores with the profile it named, each pane its own (R6).
    #[test]
    fn a_profile_name_is_written_in_the_newest_format_and_restored_per_pane() {
        let (tab, first, second) = two_distributions();
        let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
        assert_eq!(snapshot.version(), WORKSPACE_FORMAT_VERSION);
        let json = serde_json::to_string(&snapshot).expect("json");
        assert!(
            json.contains(&format!("\"version\":{WORKSPACE_FORMAT_VERSION}")),
            "{json}"
        );
        assert!(json.contains("\"profile\":\"Debian (WSL)\""), "{json}");

        let loaded: WorkspaceSnapshot = serde_json::from_str(&json).expect("this build reads it");
        assert!(loaded.validate().is_ok());
        assert_eq!(loaded, snapshot);
        let restored = loaded.restore(|_| true);
        let profile_of = |id: PaneId| {
            restored
                .panes()
                .into_iter()
                .find(|pane| pane.id() == id)
                .map(|pane| pane.connection().clone())
        };
        assert_eq!(
            profile_of(first),
            Some(PendingConnection::Local {
                shell: Some("wsl.exe".to_owned()),
                profile: Some("Ubuntu (WSL)".to_owned()),
            })
        );
        assert_eq!(
            profile_of(second),
            Some(PendingConnection::Local {
                shell: Some("wsl.exe".to_owned()),
                profile: Some("Debian (WSL)".to_owned()),
            }),
            "the second pane keeps its own profile, not the tab's"
        );
        // A blank profile is no profile.
        assert_eq!(
            PaneTarget::local_profile(Some("pwsh".to_owned()), Some("  ".to_owned())),
            PaneTarget::local(Some("pwsh".to_owned()))
        );
    }

    /// A Telnet pane needs the newest format as well: a build that wrote v2 does not
    /// know the pane and would refuse the whole layout as damaged (R6).
    #[test]
    fn a_telnet_pane_is_written_in_the_newest_format() {
        let tab = WorkspaceTab::new(
            "switch",
            PaneNode::leaf(PaneTarget::telnet(HostId::new()), TerminalMode::Classic),
        )
        .expect("title");
        let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
        assert_eq!(snapshot.version(), WORKSPACE_FORMAT_VERSION);
        let json = serde_json::to_string(&snapshot).expect("json");
        assert!(
            json.contains(&format!("\"version\":{WORKSPACE_FORMAT_VERSION}")),
            "{json}"
        );
        assert!(!readable_by(&json, WORKSPACE_V2_FORMAT_VERSION));
    }

    /// A layout without a profile name or a Telnet pane is still written as v2, byte
    /// for byte what a build that wrote v2 wrote; that build reads it, and refuses the
    /// newest format as newer instead of reading it (R6).
    #[test]
    fn a_layout_without_newer_panes_stays_v2_and_an_earlier_build_refuses_the_newest() {
        let remote = HostId::new();
        let tab_id = TabId::new();
        let pane_local = PaneId::new();
        let pane_remote = PaneId::new();
        let v2_file = serde_json::json!({
            "version": WORKSPACE_V2_FORMAT_VERSION,
            "windows": [{
                "tabs": [{
                    "id": tab_id.to_string(),
                    "title": "pwsh",
                    "root": {
                        "node": "split",
                        "axis": "left_right",
                        "ratio": 5000,
                        "first": {"node": "leaf", "pane": {
                            "id": pane_local.to_string(),
                            "mode": "classic",
                            "target": {"kind": "local", "shell": "pwsh"},
                        }},
                        "second": {"node": "leaf", "pane": {
                            "id": pane_remote.to_string(),
                            "mode": "integrated",
                            "target": {"kind": "remote", "host": remote.to_string()},
                        }},
                    },
                }],
                "panel": {"visible": false, "section": "none"},
            }],
        });
        let written_by_v2 = serde_json::to_string(&v2_file).expect("json");
        let loaded: WorkspaceSnapshot =
            serde_json::from_str(&written_by_v2).expect("the old file still loads");
        assert_eq!(loaded.version(), WORKSPACE_V2_FORMAT_VERSION);
        assert!(loaded.validate().is_ok());
        let rewritten = serde_json::to_value(&loaded).expect("json");
        assert_eq!(
            rewritten, v2_file,
            "the same layout is written back unchanged, version included"
        );
        assert!(
            !serde_json::to_string(&loaded)
                .expect("json")
                .contains("profile"),
            "no field an earlier build does not know"
        );
        let rebuilt = WorkspaceSnapshot::from_windows(loaded.windows().to_vec()).expect("rebuilt");
        assert_eq!(rebuilt.version(), WORKSPACE_V2_FORMAT_VERSION);
        assert!(readable_by(
            &serde_json::to_string(&rebuilt).expect("json"),
            WORKSPACE_V2_FORMAT_VERSION
        ));
        // A profile-less local pane is still read by the v2-era target.
        let target =
            serde_json::to_string(&PaneTarget::local(Some("pwsh".to_owned()))).expect("json");
        assert!(serde_json::from_str::<V2LocalTarget>(&target).is_ok());

        // The newest format: an earlier build's version gate refuses it before
        // anything is decoded, and its decoder would not accept the profile either.
        let (tab, _, _) = two_distributions();
        let newest = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
        let json = serde_json::to_string(&newest).expect("json");
        assert!(!readable_by(&json, WORKSPACE_V2_FORMAT_VERSION));
        assert!(readable_by(&json, WORKSPACE_FORMAT_VERSION));
        let profiled = serde_json::to_string(&PaneTarget::local_profile(
            Some("wsl.exe".to_owned()),
            Some("Debian (WSL)".to_owned()),
        ))
        .expect("json");
        assert!(serde_json::from_str::<V2LocalTarget>(&profiled).is_err());

        // A version beyond the newest is refused by this build in turn.
        let mut beyond = serde_json::to_value(&newest).expect("json");
        beyond["version"] = serde_json::json!(WORKSPACE_FORMAT_VERSION + 1);
        let decoded: WorkspaceSnapshot = serde_json::from_value(beyond).expect("decodes");
        assert!(
            decoded
                .validate()
                .is_err_and(|error| error.contains("not supported")),
            "a newer layout is refused"
        );
    }
}
