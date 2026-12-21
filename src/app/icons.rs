//! The interface's icon set and the asset source that serves it.
//!
//! Icons are small line drawings on a 24-unit grid, embedded in the binary so the
//! application never depends on files beside the executable. GPUI renders an SVG as
//! an alpha mask and fills it with the element's text colour, so one drawing serves
//! every tone and both hover states.
//!
//! They are drawn at a 1.6 stroke and never filled: at the sizes the shell uses
//! (14 for a control, 16 for a row or a heading, 20 for a state emblem) a heavier
//! line reads as a block, and a block competes with the accent. Corners are rounded
//! the same way in every drawing so a row of icons sits on one weight.

use std::borrow::Cow;

use gpui::{AssetSource, Pixels, Rgba, SharedString, Svg, prelude::*, svg};

/// One drawing in the set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// A prompt: local shells and the "new shell" action.
    Terminal,
    /// A rack unit: saved hosts.
    Server,
    /// Stacked sheets: open sessions.
    Layers,
    /// Opposed arrows: file transfers.
    Transfer,
    /// A tunnel: forwarding rules.
    Forward,
    /// A plus sign.
    Plus,
    /// A downward chevron for menus.
    ChevronDown,
    /// A rightward chevron.
    ChevronRight,
    /// A cross for closing.
    Close,
    /// A folder: the file view.
    Folder,
    /// A circular arrow: reconnect and retry.
    Refresh,
    /// Two sheets: copy.
    Copy,
    /// A globe: the interface language.
    Globe,
    /// Two letters of different sizes: text size.
    TextSize,
    /// A file with an arrow: import.
    Import,
    /// An arrow pointing right.
    ArrowRight,
    /// A magnifier: search.
    Search,
    /// A plug: connect.
    Plug,
    /// A bin: remove a record.
    Trash,
    /// Three dots: more actions.
    More,
    /// A panel edge: collapse or expand the sidebar.
    Sidebar,
    /// A sun: the light theme.
    Sun,
    /// A moon: the dark theme.
    Moon,
    /// A screen: follow the system theme.
    Monitor,
    /// A bar: minimise the window.
    Minimize,
    /// A square: maximise the window.
    Maximize,
    /// Two squares: restore the window.
    Restore,
    /// A key: key file sign-in.
    Key,
    /// A padlock: password sign-in.
    Lock,
    /// An open padlock: an unlocked vault.
    Unlock,
    /// A triangle: a command run after connecting.
    Play,
    /// An eye: show a hidden password.
    Eye,
    /// A struck eye: hide the password again.
    EyeOff,
    /// An open folder: choose a file.
    FolderOpen,
    /// A tick: a checked box.
    Check,
    /// A vertical split: panes side by side.
    SplitRight,
    /// A horizontal split: panes one above the other.
    SplitDown,
    /// Four corners: zoom the active pane.
    Zoom,
    /// A pencil: edit a record.
    Pencil,
    /// A leftward chevron.
    ChevronLeft,
    /// An upward chevron.
    ChevronUp,
    /// Sliders: settings.
    Settings,
    /// A sheet: a file.
    File,
    /// An arrow out of a tray: upload.
    Upload,
    /// An arrow into a tray: download.
    Download,
    /// A folder with a plus: new folder.
    FolderPlus,
    /// An arrow pointing up: the parent folder.
    ArrowUp,
    /// A square: stop.
    Stop,
    /// Two upright bars: pause.
    Pause,
    /// An outlined star: mark as a favourite.
    Star,
    /// A filled star: a favourite.
    StarFilled,
    /// Rows with a mark at their start: the list of every open tab.
    TabList,
    /// A ring with ticks on its four sides: the remote files follow the terminal's
    /// directory.
    Follow,
    /// A clock face: what was reached recently.
    Clock,
    /// A funnel: narrow and order a list.
    Filter,
    /// A triangle with an exclamation mark: a warning.
    AlertTriangle,
    /// A circle with an "i": neutral information.
    Info,
    /// A circle with an exclamation mark: an error or danger.
    AlertCircle,
    /// A magnifier with a plus: show the picture larger.
    ZoomIn,
    /// A magnifier with a minus: show the picture smaller.
    ZoomOut,
    /// A frame with corners pointing out: fit the picture to the window.
    Fit,
    /// Corners pointing inward: leave full screen.
    FullscreenExit,
    /// Four rounded squares: hosts laid out as cards.
    Grid,
    /// Three bars: hosts laid out as dense rows.
    Rows,
    /// A camera: take a screenshot.
    Camera,
    /// A four-pointed spark: the AI assistant.
    Sparkle,
    /// Broadcast input: one tab's terminals typed into together (R1).
    Broadcast,
    /// Corner brackets around a point: focus mode, which hides the chrome around the
    /// work. Unlike [`Self::Zoom`] it has a centre, and unlike [`Self::Maximize`] and
    /// [`Self::Fit`] it has no frame.
    Focus,
    /// A box with an arrow leaving its corner: move a pane out into a tab of its own.
    PopOut,
}

impl Icon {
    /// Every icon, for the asset listing and the tests.
    pub const ALL: [Self; 69] = [
        Self::Terminal,
        Self::Server,
        Self::Layers,
        Self::Transfer,
        Self::Forward,
        Self::Plus,
        Self::ChevronDown,
        Self::ChevronRight,
        Self::Close,
        Self::Folder,
        Self::Refresh,
        Self::Copy,
        Self::Globe,
        Self::TextSize,
        Self::Import,
        Self::ArrowRight,
        Self::Search,
        Self::Plug,
        Self::Trash,
        Self::More,
        Self::Sidebar,
        Self::Sun,
        Self::Moon,
        Self::Monitor,
        Self::Minimize,
        Self::Maximize,
        Self::Restore,
        Self::Key,
        Self::Lock,
        Self::Unlock,
        Self::Play,
        Self::Eye,
        Self::EyeOff,
        Self::FolderOpen,
        Self::Check,
        Self::SplitRight,
        Self::SplitDown,
        Self::Zoom,
        Self::Pencil,
        Self::ChevronLeft,
        Self::ChevronUp,
        Self::Settings,
        Self::File,
        Self::Upload,
        Self::Download,
        Self::FolderPlus,
        Self::ArrowUp,
        Self::Stop,
        Self::Pause,
        Self::Star,
        Self::StarFilled,
        Self::TabList,
        Self::Follow,
        Self::Clock,
        Self::Filter,
        Self::AlertTriangle,
        Self::Info,
        Self::AlertCircle,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::Fit,
        Self::FullscreenExit,
        Self::Camera,
        Self::Grid,
        Self::Rows,
        Self::Sparkle,
        Self::Broadcast,
        Self::Focus,
        Self::PopOut,
    ];

    /// The asset path GPUI asks the source for.
    pub fn path(self) -> &'static str {
        match self {
            Self::Terminal => "icons/terminal.svg",
            Self::Server => "icons/server.svg",
            Self::Layers => "icons/layers.svg",
            Self::Transfer => "icons/transfer.svg",
            Self::Forward => "icons/forward.svg",
            Self::Plus => "icons/plus.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::Close => "icons/close.svg",
            Self::Folder => "icons/folder.svg",
            Self::Refresh => "icons/refresh.svg",
            Self::Copy => "icons/copy.svg",
            Self::Globe => "icons/globe.svg",
            Self::TextSize => "icons/text-size.svg",
            Self::Import => "icons/import.svg",
            Self::ArrowRight => "icons/arrow-right.svg",
            Self::Search => "icons/search.svg",
            Self::Plug => "icons/plug.svg",
            Self::Trash => "icons/trash.svg",
            Self::More => "icons/more.svg",
            Self::Sidebar => "icons/sidebar.svg",
            Self::Sun => "icons/sun.svg",
            Self::Moon => "icons/moon.svg",
            Self::Monitor => "icons/monitor.svg",
            Self::Minimize => "icons/minimize.svg",
            Self::Maximize => "icons/maximize.svg",
            Self::Restore => "icons/restore.svg",
            Self::Key => "icons/key.svg",
            Self::Lock => "icons/lock.svg",
            Self::Unlock => "icons/unlock.svg",
            Self::Play => "icons/play.svg",
            Self::Eye => "icons/eye.svg",
            Self::EyeOff => "icons/eye-off.svg",
            Self::FolderOpen => "icons/folder-open.svg",
            Self::Check => "icons/check.svg",
            Self::SplitRight => "icons/split-right.svg",
            Self::SplitDown => "icons/split-down.svg",
            Self::Zoom => "icons/zoom.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::ChevronLeft => "icons/chevron-left.svg",
            Self::ChevronUp => "icons/chevron-up.svg",
            Self::Settings => "icons/settings.svg",
            Self::File => "icons/file.svg",
            Self::Upload => "icons/upload.svg",
            Self::Download => "icons/download.svg",
            Self::FolderPlus => "icons/folder-plus.svg",
            Self::ArrowUp => "icons/arrow-up.svg",
            Self::Stop => "icons/stop.svg",
            Self::Pause => "icons/pause.svg",
            Self::Star => "icons/star.svg",
            Self::StarFilled => "icons/star-filled.svg",
            Self::TabList => "icons/tab-list.svg",
            Self::Follow => "icons/follow.svg",
            Self::Clock => "icons/clock.svg",
            Self::Filter => "icons/filter.svg",
            Self::AlertTriangle => "icons/alert-triangle.svg",
            Self::Info => "icons/info.svg",
            Self::AlertCircle => "icons/alert-circle.svg",
            Self::ZoomIn => "icons/zoom-in.svg",
            Self::ZoomOut => "icons/zoom-out.svg",
            Self::Fit => "icons/fit.svg",
            Self::FullscreenExit => "icons/fullscreen-exit.svg",
            Self::Camera => "icons/camera.svg",
            Self::Grid => "icons/grid.svg",
            Self::Rows => "icons/rows.svg",
            Self::Sparkle => "icons/sparkle.svg",
            Self::Broadcast => "icons/broadcast.svg",
            Self::Focus => "icons/focus.svg",
            Self::PopOut => "icons/pop-out.svg",
        }
    }

    /// The drawing itself: the inner elements of a 24×24 stroked SVG.
    fn body(self) -> &'static str {
        match self {
            Self::Terminal => {
                r#"<rect x="2.6" y="4.2" width="18.8" height="15.6" rx="2.6"/><path d="M7.2 9.6l2.9 2.4-2.9 2.4"/><path d="M12.6 14.9h4.2"/>"#
            }
            Self::Server => {
                r#"<rect x="3.2" y="3.6" width="17.6" height="7" rx="1.8"/><rect x="3.2" y="13.4" width="17.6" height="7" rx="1.8"/><path d="M7 7.1h.01"/><path d="M7 16.9h.01"/>"#
            }
            Self::Layers => {
                r#"<path d="M12 3l9 4.5-9 4.5-9-4.5z"/><path d="M3 12l9 4.5 9-4.5"/><path d="M3 16.5l9 4.5 9-4.5"/>"#
            }
            Self::Transfer => {
                r#"<path d="M7 20V4"/><path d="M3 8l4-4 4 4"/><path d="M17 4v16"/><path d="M21 16l-4 4-4-4"/>"#
            }
            Self::Forward => {
                r#"<path d="M4 8h10"/><path d="M11 5l3 3-3 3"/><path d="M20 16H10"/><path d="M13 13l-3 3 3 3"/><path d="M18 4v4"/><path d="M6 16v4"/>"#
            }
            Self::Plus => r#"<path d="M12 5v14"/><path d="M5 12h14"/>"#,
            Self::ChevronDown => r#"<path d="M6 9l6 6 6-6"/>"#,
            Self::ChevronRight => r#"<path d="M9 6l6 6-6 6"/>"#,
            Self::Close => r#"<path d="M6 6l12 12"/><path d="M18 6L6 18"/>"#,
            Self::Folder => {
                r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#
            }
            Self::Refresh => r#"<path d="M20 12a8 8 0 1 1-2.34-5.66"/><path d="M20 4v5h-5"/>"#,
            Self::Copy => {
                r#"<rect x="8.5" y="8.5" width="12" height="12" rx="2"/><path d="M15.5 8.5V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v7.5a2 2 0 0 0 2 2h2.5"/>"#
            }
            Self::Globe => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3z"/>"#
            }
            Self::TextSize => {
                r#"<path d="M3 19l5-13 5 13"/><path d="M4.8 14.5h6.4"/><path d="M14.5 19l3.25-8 3.25 8"/><path d="M15.6 16.3h4.3"/>"#
            }
            Self::Import => {
                r#"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/><path d="M12 11.5v6"/><path d="M9.5 15l2.5 2.5 2.5-2.5"/>"#
            }
            Self::ArrowRight => r#"<path d="M5 12h14"/><path d="M13 6l6 6-6 6"/>"#,
            Self::Search => r#"<circle cx="11" cy="11" r="7"/><path d="M20 20l-4-4"/>"#,
            Self::Plug => {
                r#"<path d="M9 3v5"/><path d="M15 3v5"/><path d="M6 8h12v3a6 6 0 0 1-12 0z"/><path d="M12 17v4"/>"#
            }
            Self::Trash => {
                r#"<path d="M4 7h16"/><path d="M10 11v6"/><path d="M14 11v6"/><path d="M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12"/><path d="M9 7V4.5A1.5 1.5 0 0 1 10.5 3h3A1.5 1.5 0 0 1 15 4.5V7"/>"#
            }
            // Three ringed dots rather than zero-length strokes: a stroke-width dot is only
            // as wide as the line (1.6 of 24), which vanished next to its neighbours.
            Self::More => {
                r#"<circle cx="5.5" cy="12" r="1.2"/><circle cx="12" cy="12" r="1.2"/><circle cx="18.5" cy="12" r="1.2"/>"#
            }
            Self::Sidebar => {
                r#"<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M9 4v16"/>"#
            }
            Self::Sun => {
                r#"<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2"/><path d="M12 19.5v2"/><path d="M4.6 4.6l1.4 1.4"/><path d="M18 18l1.4 1.4"/><path d="M2.5 12h2"/><path d="M19.5 12h2"/><path d="M4.6 19.4L6 18"/><path d="M18 6l1.4-1.4"/>"#
            }
            Self::Moon => r#"<path d="M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z"/>"#,
            Self::Monitor => {
                r#"<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8"/><path d="M12 16v4"/>"#
            }
            Self::Minimize => r#"<path d="M6 12h12"/>"#,
            Self::Maximize => r#"<rect x="5.5" y="5.5" width="13" height="13" rx="1.5"/>"#,
            Self::Restore => {
                r#"<rect x="5" y="8.5" width="10.5" height="10.5" rx="1.5"/><path d="M8.5 8.5V6.5A1.5 1.5 0 0 1 10 5h7.5A1.5 1.5 0 0 1 19 6.5V14a1.5 1.5 0 0 1-1.5 1.5h-2"/>"#
            }
            Self::Key => {
                r#"<circle cx="8" cy="15" r="4"/><path d="M11 12l8-8"/><path d="M16 7l3 3"/><path d="M14 9l2 2"/>"#
            }
            Self::Lock => {
                r#"<rect x="4.5" y="10.5" width="15" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>"#
            }
            Self::Unlock => {
                r#"<rect x="4.5" y="10.5" width="15" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 7.6-1.7"/>"#
            }
            Self::Play => r#"<path d="M7 5l12 7-12 7z"/>"#,
            Self::Eye => {
                r#"<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>"#
            }
            Self::EyeOff => {
                r#"<path d="M3 3l18 18"/><path d="M10.6 5.6A9.6 9.6 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a16 16 0 0 1-3 3.8"/><path d="M6.6 6.6C4 8.3 2.5 12 2.5 12S6 18.5 12 18.5a9 9 0 0 0 4.4-1.1"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2"/>"#
            }
            Self::FolderOpen => {
                r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h7a2 2 0 0 1 2 2V11"/><path d="M3 7v10a2 2 0 0 0 2 2h12.5a2 2 0 0 0 1.9-1.4L21.5 12H7.2a2 2 0 0 0-1.9 1.4L3 19"/>"#
            }
            Self::Check => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
            Self::SplitRight => {
                r#"<rect x="3.5" y="4" width="17" height="16" rx="2"/><path d="M12 4v16"/>"#
            }
            Self::SplitDown => {
                r#"<rect x="4" y="3.5" width="16" height="17" rx="2"/><path d="M4 12h16"/>"#
            }
            Self::Zoom => {
                r#"<path d="M9 4H5.5A1.5 1.5 0 0 0 4 5.5V9"/><path d="M15 4h3.5A1.5 1.5 0 0 1 20 5.5V9"/><path d="M20 15v3.5a1.5 1.5 0 0 1-1.5 1.5H15"/><path d="M9 20H5.5A1.5 1.5 0 0 1 4 18.5V15"/>"#
            }
            Self::Pencil => {
                r#"<path d="M4 20h4L19 9a2.83 2.83 0 0 0-4-4L4 16z"/><path d="M13.5 6.5l4 4"/>"#
            }
            Self::ChevronLeft => r#"<path d="M15 6l-6 6 6 6"/>"#,
            Self::ChevronUp => r#"<path d="M6 15l6-6 6 6"/>"#,
            Self::Settings => {
                r#"<path d="M4 7h9"/><path d="M17 7h3"/><circle cx="15" cy="7" r="2"/><path d="M4 17h3"/><path d="M11 17h9"/><circle cx="9" cy="17" r="2"/>"#
            }
            Self::File => {
                r#"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>"#
            }
            Self::Upload => {
                r#"<path d="M12 15V4"/><path d="M7.5 8.5L12 4l4.5 4.5"/><path d="M5 20h14"/>"#
            }
            Self::Download => {
                r#"<path d="M12 4v11"/><path d="M7.5 10.5L12 15l4.5-4.5"/><path d="M5 20h14"/>"#
            }
            Self::FolderPlus => {
                r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M12 10.5v6"/><path d="M9 13.5h6"/>"#
            }
            Self::ArrowUp => r#"<path d="M12 19V5"/><path d="M6 11l6-6 6 6"/>"#,
            Self::Stop => r#"<rect x="6.5" y="6.5" width="11" height="11" rx="2"/>"#,
            Self::Pause => r#"<path d="M9 6v12"/><path d="M15 6v12"/>"#,
            Self::Star => {
                r#"<path d="M12 3.4l2.66 5.39 5.94.86-4.3 4.19 1.02 5.92L12 16.97l-5.32 2.79 1.02-5.92-4.3-4.19 5.94-.86z"/>"#
            }
            Self::StarFilled => {
                r#"<path d="M12 3.4l2.66 5.39 5.94.86-4.3 4.19 1.02 5.92L12 16.97l-5.32 2.79 1.02-5.92-4.3-4.19 5.94-.86z" fill="black"/>"#
            }
            Self::TabList => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2.6"/><path d="M7 9h.01"/><path d="M10.5 9H17"/><path d="M7 12.5h.01"/><path d="M10.5 12.5H17"/><path d="M7 16h.01"/><path d="M10.5 16H17"/>"#
            }
            Self::Follow => {
                r#"<circle cx="12" cy="12" r="6.5"/><circle cx="12" cy="12" r="2"/><path d="M12 2.5v3"/><path d="M12 18.5v3"/><path d="M2.5 12h3"/><path d="M18.5 12h3"/>"#
            }
            Self::Grid => {
                r#"<rect x="4" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="4" y="13.5" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="13.5" width="6.5" height="6.5" rx="1.6"/>"#
            }
            Self::Rows => {
                r#"<rect x="4" y="4.5" width="16" height="4" rx="1.4"/><rect x="4" y="10" width="16" height="4" rx="1.4"/><rect x="4" y="15.5" width="16" height="4" rx="1.4"/>"#
            }
            Self::Clock => r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>"#,
            Self::Filter => r#"<path d="M4 5.5h16l-6.2 7.3V18l-3.6 1.8v-7z"/>"#,
            Self::AlertTriangle => {
                r#"<path d="M10.3 4.3L2.8 17.5A2 2 0 0 0 4.5 20.5h15a2 2 0 0 0 1.7-3L13.7 4.3a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4.5"/><path d="M12 17h.01"/>"#
            }
            Self::Info => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v5"/><path d="M12 8h.01"/>"#
            }
            Self::AlertCircle => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M12 8v4.5"/><path d="M12 16h.01"/>"#
            }
            Self::ZoomIn => {
                r#"<circle cx="10.5" cy="10.5" r="6"/><path d="M15 15l4.5 4.5"/><path d="M8 10.5h5"/><path d="M10.5 8v5"/>"#
            }
            Self::ZoomOut => {
                r#"<circle cx="10.5" cy="10.5" r="6"/><path d="M15 15l4.5 4.5"/><path d="M8 10.5h5"/>"#
            }
            Self::Fit => {
                r#"<rect x="3.5" y="5" width="17" height="14" rx="1.5"/><path d="M7 9.5V8h1.5"/><path d="M17 9.5V8h-1.5"/><path d="M17 14.5V16h-1.5"/><path d="M7 14.5V16h1.5"/>"#
            }
            Self::FullscreenExit => {
                r#"<path d="M9 4v3.5A1.5 1.5 0 0 1 7.5 9H4"/><path d="M15 4v3.5A1.5 1.5 0 0 0 16.5 9H20"/><path d="M20 15h-3.5a1.5 1.5 0 0 0-1.5 1.5V20"/><path d="M4 15h3.5A1.5 1.5 0 0 1 9 16.5V20"/>"#
            }
            Self::Sparkle => {
                r#"<path d="M11 3.5c.6 4 2.5 5.9 6.5 6.5-4 .6-5.9 2.5-6.5 6.5-.6-4-2.5-5.9-6.5-6.5 4-.6 5.9-2.5 6.5-6.5z"/><path d="M18.5 14.5v5"/><path d="M16 17h5"/>"#
            }
            Self::Broadcast => {
                r#"<circle cx="12" cy="12" r="1.8"/><path d="M8.6 8.6a4.8 4.8 0 0 0 0 6.8"/><path d="M15.4 8.6a4.8 4.8 0 0 1 0 6.8"/><path d="M5.6 5.6a9 9 0 0 0 0 12.8"/><path d="M18.4 5.6a9 9 0 0 1 0 12.8"/>"#
            }
            Self::Focus => {
                r#"<path d="M3.5 8V5A1.5 1.5 0 0 1 5 3.5h3"/><path d="M16 3.5h3A1.5 1.5 0 0 1 20.5 5v3"/><path d="M20.5 16v3a1.5 1.5 0 0 1-1.5 1.5h-3"/><path d="M8 20.5H5A1.5 1.5 0 0 1 3.5 19v-3"/><circle cx="12" cy="12" r="3"/>"#
            }
            Self::PopOut => {
                r#"<path d="M18 13.5v5a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 4 18.5v-11A1.5 1.5 0 0 1 5.5 6h5"/><path d="M14.5 4H20v5.5"/><path d="M20 4l-8.5 8.5"/>"#
            }
            Self::Camera => {
                r#"<path d="M4 8.5A1.5 1.5 0 0 1 5.5 7h2l1.5-2h6l1.5 2h2A1.5 1.5 0 0 1 20 8.5v9a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 4 17.5z"/><circle cx="12" cy="12.5" r="3.5"/>"#
            }
        }
    }

    /// The complete SVG document for this icon.
    pub fn svg_source(self) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
            self.body()
        )
    }

    fn from_path(path: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.path() == path)
    }
}

/// Serves the embedded icons to GPUI.
pub struct Assets;

/// The logo drawn inside the window.
///
/// A 256px copy of the application icon: the window draws it at 64pt at most, and the
/// decoded image stays cached (and uploaded to the GPU) for as long as the window
/// lives, so the 1024px icon would hold 4 MB twice over for nothing.
pub const APP_ICON: &str = "icons/shellune-mark.png";

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../../assets/icons/shellune-mark.png"
            ))));
        }
        if let Some(document) = crate::app::os_icons::svg(path) {
            return Ok(Some(Cow::Owned(document.into_bytes())));
        }
        Ok(Icon::from_path(path).map(|icon| Cow::Owned(icon.svg_source().into_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .into_iter()
            .map(Icon::path)
            .chain(std::iter::once(APP_ICON))
            .chain(crate::app::os_icons::all())
            .filter(|candidate| candidate.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

/// An icon element of one size and colour.
pub fn icon(icon: Icon, size: Pixels, color: Rgba) -> Svg {
    svg()
        .path(icon.path())
        .flex_none()
        .size(size)
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{Assets, Icon};
    use gpui::AssetSource;

    #[test]
    fn every_icon_has_a_unique_path_and_valid_svg_asset() {
        let assets = Assets;
        let mut paths = HashSet::new();
        for icon in Icon::ALL {
            let path = icon.path();
            assert!(paths.insert(path), "duplicate icon path: {path}");
            let bytes = assets
                .load(path)
                .expect("asset load succeeds")
                .expect("icon asset exists");
            let svg = String::from_utf8(bytes.into_owned()).expect("svg is valid utf-8");
            assert!(svg.starts_with("<svg "), "{path}: {svg}");
            assert!(svg.contains(r#"viewBox="0 0 24 24""#), "{path}: {svg}");
            assert!(svg.contains(r#"stroke-width="1.6""#), "{path}: {svg}");
            assert!(svg.ends_with("</svg>"), "{path}: {svg}");
        }
    }

    #[test]
    fn focus_and_pop_out_are_drawn_apart_from_the_window_and_zoom_shapes() {
        for icon in [Icon::Focus, Icon::PopOut] {
            for other in [Icon::Maximize, Icon::Zoom, Icon::Fit] {
                assert_ne!(
                    icon.svg_source(),
                    other.svg_source(),
                    "{icon:?} vs {other:?}"
                );
            }
        }
        assert_ne!(Icon::Focus.svg_source(), Icon::PopOut.svg_source());
    }

    #[test]
    fn the_icon_files_in_assets_are_the_drawings_the_binary_embeds() {
        // The binary serves the inline drawing; the copy under assets/icons is for
        // reading and review, so it has to be the same document.
        for (icon, file) in [
            (Icon::Focus, include_str!("../../assets/icons/focus.svg")),
            (Icon::PopOut, include_str!("../../assets/icons/pop-out.svg")),
        ] {
            assert_eq!(file.trim_end(), icon.svg_source(), "{icon:?}");
        }
    }

    #[test]
    fn semantic_toast_icons_are_registered_in_the_set() {
        for icon in [Icon::AlertTriangle, Icon::Info, Icon::AlertCircle] {
            assert!(
                Icon::ALL.contains(&icon),
                "{icon:?} must be listed in Icon::ALL"
            );
            assert!(
                Assets.load(icon.path()).expect("load succeeds").is_some(),
                "{icon:?} must resolve from Assets"
            );
        }
    }
}
