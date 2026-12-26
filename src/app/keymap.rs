//! The action catalogue and the key bindings in force (R3—R5).
//!
//! Every shortcut the window offers is one entry of [`ACTIONS`]: a stable
//! identifier, the input context it applies in, its names in both languages and the
//! default keystrokes for each platform. Nothing else in the application writes a
//! shortcut string down, so the settings page, the command palette, the tooltips and
//! the GPUI key map can never disagree about which key does what.
//!
//! The bindings actually in force are a [`Keymap`]: the catalogue's defaults with the
//! user's changes laid over them. A change is a keystroke replacement or an explicit
//! unbinding, which is how a combination is handed back to a terminal program. Two
//! actions may never share a keystroke in contexts that can be true at the same time;
//! a saved set that does is replaced by the defaults and reported instead of being
//! half-applied.
//!
//! Escape, Ctrl+C and Ctrl+L never enter the catalogue: they belong to the program
//! running in a terminal, and an action list that could take them away would let a
//! setting break the shell.

use gpui::{KeyBinding, Keystroke};

use crate::app::actions::{
    CloseActiveTab, CycleTextSize, DismissNotice, FilesDownload, FilesUpload, FocusPaneDown,
    FocusPaneLeft, FocusPaneRight, FocusPaneUp, GoToHosts, GoToLocalShells, GoToSettings,
    MovePaneDown, MovePaneLeft, MovePaneRight, MovePaneUp, MoveTabLeft, MoveTabRight,
    NewLocalShell, NewWindow, NextDestination, NextTab, OpenPalette, PreviousDestination,
    PreviousTab, ReconnectSession, ResizePaneDown, ResizePaneLeft, ResizePaneRight, ResizePaneUp,
    SelectTab1, SelectTab2, SelectTab3, SelectTab4, SelectTab5, SelectTab6, SelectTab7, SelectTab8,
    SelectTab9, SplitPaneDown, SplitPaneRight, TerminalCopy, TerminalPaste, TerminalSearch,
    ToggleBottomDrawer, ToggleLanguage, ToggleSidebar, ZoomPane,
};

gpui::actions!(
    shellune,
    [
        ToggleFocusMode,
        TerminalJumpBottom,
        TerminalContextMenu,
        TerminalToolsMenu,
        TerminalFocusBlocks,
        TerminalInlineAi,
        TerminalFontIncrease,
        TerminalFontDecrease,
        TerminalFontReset,
        AiTogglePanel,
        AiAskSelection,
        GoToAi,
        NotesTogglePanel,
        NotesNew,
        NotesTogglePreview,
        GoToNotes,
        MonitorTogglePanel,
        McpApprovalFocus,
        McpApprovalFocusPrev,
        OpenTabsOverview,
        FocusTabStrip,
        ToggleBroadcast,
        OpenCommandHistory,
        HostsPageNew
    ]
);
use crate::app::copy::Locale;
use crate::app::nav::{Destination, Platform};
use shellune_storage::{KeymapEntry, KeymapPreferences};

/// Key context of the whole shell, terminals included.
pub const KEY_CONTEXT: &str = "Shellune";

/// Key context of a terminal pane's grid.
///
/// A shortcut bound to [`KEY_CONTEXT`] is resolved before the pane ever sees the key,
/// so the combinations a program needs must not be bound there. Two matter most:
/// Escape, because it is how Vim and less leave insert mode, and Ctrl+L, which the
/// shell reads as "clear the screen".
pub const TERMINAL_KEY_CONTEXT: &str = "Terminal";

/// The context the shell's own shortcuts apply in: everywhere but a terminal.
///
/// Written as a predicate rather than a plain identifier because a pane is inside the
/// shell context too, so excluding it has to be said out loud.
pub const APP_KEY_CONTEXT: &str = "Shellune && !Terminal";

/// Key context of the hosts page, around its search, its list and its sidebar.
pub const HOSTS_KEY_CONTEXT: &str = "HostsPage";

/// The keys the hosts page answers itself, bound in [`HOSTS_KEY_CONTEXT`].
///
/// Ctrl+N on Windows and Linux, Cmd+N on macOS makes a new host while the page has the
/// keyboard (ADR-3), as the page's "New host" tooltip says. macOS binds the same Cmd+N
/// to a new window everywhere, and a binding runs before any key listener sees the
/// key, so the page could never answer it there. Bound in the page's own, deeper
/// context the page's binding is resolved first; when the page does not take the key
/// (something over it holds the keyboard, or the sidebar has it) the action steps
/// aside and the key goes on to whatever else is bound to it, a new window included.
///
/// These are not in [`ACTIONS`]: they cannot be rebound and change nothing else, and
/// a [`Keymap`] of the user's own leaves them in place.
#[must_use]
pub fn page_bindings(platform: Platform) -> Vec<KeyBinding> {
    vec![KeyBinding::new(
        &format!("{}-n", platform.keystroke_modifier()),
        HostsPageNew,
        Some(HOSTS_KEY_CONTEXT),
    )]
}

/// The input context an action's shortcut applies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Context {
    /// Anywhere in the shell, termininals included: a combination no shell program
    /// reads on its own.
    Shell,
    /// In the shell, but not while a terminal has the keyboard.
    OutsideTerminal,
    /// Inside a terminal, for the actions that act on the program's screen.
    Terminal,
}

impl Context {
    /// Every context, in the order the settings list them.
    pub const ALL: [Self; 3] = [Self::Terminal, Self::Shell, Self::OutsideTerminal];

    /// The identifier written next to a saved binding.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::OutsideTerminal => "outside-terminal",
            Self::Terminal => "terminal",
        }
    }

    /// The context read back from a saved binding, if this build still knows it.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|context| context.id() == id)
    }

    /// The predicate GPUI matches against the focus path.
    #[must_use]
    pub fn predicate(self) -> &'static str {
        match self {
            Self::Shell => KEY_CONTEXT,
            Self::OutsideTerminal => APP_KEY_CONTEXT,
            Self::Terminal => TERMINAL_KEY_CONTEXT,
        }
    }

    /// Name of the context in the current language.
    #[must_use]
    pub fn label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Terminal, Locale::English) => "In a terminal",
            (Self::Terminal, Locale::Chinese) => "终端内",
            (Self::Shell, Locale::English) => "Everywhere",
            (Self::Shell, Locale::Chinese) => "所有位置",
            (Self::OutsideTerminal, Locale::English) => "Outside a terminal",
            (Self::OutsideTerminal, Locale::Chinese) => "终端外",
        }
    }

    /// Whether a key bound in this context can also be pressed while the other one
    /// holds, which is what makes two actions collide.
    ///
    /// A terminal pane sits inside the shell, so a shell-wide binding is resolved
    /// before the pane sees the key. The two "terminal" and "outside a terminal" parts
    /// are exclusive by construction.
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (left, right) if left == right => true,
            (Self::Terminal, Self::OutsideTerminal) | (Self::OutsideTerminal, Self::Terminal) => {
                false
            }
            _ => true,
        }
    }
}

/// A default binding written as something the platform decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultKey {
    /// The same keystroke on every platform.
    Literal(&'static str),
    /// The platform's command modifier in front of a key: Ctrl on Windows and Linux,
    /// Cmd on macOS.
    Modifier(&'static str),
    /// The platform's command modifier combined with Alt/Option, in canonical order:
    /// `alt-cmd-<key>` on macOS, `ctrl-alt-<key>` on Windows and Linux.
    ModifierAlt(&'static str),
    /// The platform's command modifier combined with Alt/Option and Shift, in canonical
    /// order: `alt-cmd-shift-<key>` on macOS, `ctrl-alt-shift-<key>` on Windows/Linux.
    ModifierAltShift(&'static str),
    /// A page's own number shortcut.
    Page(Destination),
    /// The platform's new-shell shortcut.
    NewShell,
    /// The platform's new-window shortcut (Cmd+N on macOS, Ctrl+Alt+N on Windows/Linux).
    NewWindow,
    /// The platform's command palette shortcut (`Cmd+Shift+P` + `Cmd+K` on macOS,
    /// `Ctrl+Shift+P` on Windows/Linux).
    Palette,
    /// Outside-terminal command palette shortcut (`Ctrl+K` on Windows/Linux only,
    /// preserving terminal `Ctrl+K` kill-to-EOL per R10).
    PaletteOutside,
    /// Platform-intuitive split right default (`Cmd+D` + `Alt+Shift+=` on macOS,
    /// `Alt+Shift+=` + `Ctrl+Alt+D` on Windows/Linux).
    SplitRight,
    /// Platform-intuitive split down default (`Alt+Cmd+D` + `Alt+Shift+-` on macOS,
    /// `Alt+Shift+-` + `Ctrl+Alt+Shift+D` on Windows/Linux).
    SplitDown,
    /// The platform's close-session shortcut.
    CloseSession,
    /// The platform's in-terminal search shortcut.
    Search,
    /// The platform's next and previous tab shortcuts.
    NextTab,
    PreviousTab,
    /// Jumping straight to tab `n`, one-based.
    TabJump(usize),
    /// The platform's back-to-bottom shortcut: Ctrl+Shift+End on Windows and Linux,
    /// ⌘↓ on macOS.
    JumpBottom,
}

impl DefaultKey {
    /// The keystrokes of this default on one platform.
    #[must_use]
    pub fn keystrokes(self, platform: Platform) -> Vec<String> {
        match self {
            Self::Literal(keystroke) => vec![(*keystroke).to_owned()],
            Self::Modifier(key) => vec![format!("{}-{key}", platform.keystroke_modifier())],
            Self::ModifierAlt(key) => vec![match platform {
                Platform::MacOs => format!("alt-cmd-{key}"),
                Platform::Windows | Platform::Linux => format!("ctrl-alt-{key}"),
            }],
            Self::ModifierAltShift(key) => vec![match platform {
                Platform::MacOs => format!("alt-cmd-shift-{key}"),
                Platform::Windows | Platform::Linux => format!("ctrl-alt-shift-{key}"),
            }],
            Self::Page(destination) => vec![destination.keystroke(platform)],
            Self::NewShell => vec![platform.new_shell_keystroke().to_owned()],
            Self::NewWindow => vec![match platform {
                Platform::MacOs => "cmd-n".to_owned(),
                Platform::Windows | Platform::Linux => "ctrl-alt-n".to_owned(),
            }],
            Self::Palette => match platform {
                Platform::MacOs => {
                    vec![platform.palette_keystroke().to_owned(), "cmd-k".to_owned()]
                }
                Platform::Windows | Platform::Linux => {
                    vec![platform.palette_keystroke().to_owned()]
                }
            },
            Self::PaletteOutside => match platform {
                Platform::MacOs => Vec::new(),
                Platform::Windows | Platform::Linux => vec!["ctrl-k".to_owned()],
            },
            Self::SplitRight => match platform {
                Platform::MacOs => vec!["cmd-d".to_owned(), "alt-shift-=".to_owned()],
                Platform::Windows | Platform::Linux => {
                    vec!["alt-shift-=".to_owned(), "ctrl-alt-d".to_owned()]
                }
            },
            Self::SplitDown => match platform {
                Platform::MacOs => vec!["alt-cmd-d".to_owned(), "alt-shift--".to_owned()],
                Platform::Windows | Platform::Linux => {
                    vec!["alt-shift--".to_owned(), "ctrl-alt-shift-d".to_owned()]
                }
            },
            Self::CloseSession => vec![platform.close_tab_keystroke().to_owned()],
            Self::Search => vec![platform.search_keystroke().to_owned()],
            Self::NextTab => {
                let primary = platform.tab_cycle_keystrokes().0.to_owned();
                let alias = match platform {
                    Platform::MacOs => "ctrl-tab",
                    Platform::Windows | Platform::Linux => "ctrl-pagedown",
                };
                vec![primary, alias.to_owned()]
            }
            Self::PreviousTab => {
                let primary = platform.tab_cycle_keystrokes().1.to_owned();
                let alias = match platform {
                    Platform::MacOs => "ctrl-shift-tab",
                    Platform::Windows | Platform::Linux => "ctrl-pageup",
                };
                vec![primary, alias.to_owned()]
            }
            Self::TabJump(number) => vec![format!("{}-{number}", platform.tab_jump_modifier())],
            Self::JumpBottom => vec![match platform {
                Platform::MacOs => "cmd-down".to_owned(),
                Platform::Windows | Platform::Linux => "ctrl-shift-end".to_owned(),
            }],
        }
    }
}

/// One action of the catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionSpec {
    /// Stable identifier, written next to a saved binding.
    pub id: &'static str,
    /// Where the shortcut applies.
    pub context: Context,
    /// Name in English.
    pub name_en: &'static str,
    /// Name in Chinese.
    pub name_zh: &'static str,
    /// Default keystrokes; more than one means the action has an alias.
    pub defaults: &'static [DefaultKey],
}

impl ActionSpec {
    /// The action's name in the current language.
    #[must_use]
    pub fn name(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::English => self.name_en,
            Locale::Chinese => self.name_zh,
        }
    }

    /// The default keystrokes on one platform.
    #[must_use]
    pub fn default_keystrokes(&self, platform: Platform) -> Vec<String> {
        self.defaults
            .iter()
            .flat_map(|default| default.keystrokes(platform))
            .collect()
    }
}

/// Every shortcut the shell offers, in the order the settings page lists them.
///
/// The window actions come first, then the terminal ones. Nothing here may take a key
/// a program reads on its own while it runs; the terminal entries use the shifted
/// forms for exactly that reason.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        id: "nav.local",
        context: Context::Shell,
        name_en: "Go to workspace",
        name_zh: "前往活动工作区",
        defaults: &[DefaultKey::Page(Destination::LocalShells)],
    },
    ActionSpec {
        id: "nav.hosts",
        context: Context::Shell,
        name_en: "Go to hosts",
        name_zh: "前往主机",
        defaults: &[DefaultKey::Page(Destination::Hosts)],
    },
    ActionSpec {
        id: "nav.settings",
        context: Context::Shell,
        name_en: "Go to settings",
        name_zh: "前往设置",
        defaults: &[
            DefaultKey::Page(Destination::Settings),
            DefaultKey::Modifier(","),
        ],
    },
    ActionSpec {
        id: "nav.ai",
        context: Context::Shell,
        name_en: "Go to AI workspace",
        name_zh: "前往 AI 工作区",
        defaults: &[DefaultKey::ModifierAlt("i")],
    },
    ActionSpec {
        id: "nav.notes",
        context: Context::Shell,
        name_en: "Go to Runbook notes workspace",
        name_zh: "前往运维笔记工作区",
        defaults: &[DefaultKey::ModifierAlt("r")],
    },
    ActionSpec {
        id: "nav.next",
        context: Context::Shell,
        name_en: "Next page",
        name_zh: "下一个页面",
        defaults: &[DefaultKey::ModifierAlt("]")],
    },
    ActionSpec {
        id: "nav.previous",
        context: Context::Shell,
        name_en: "Previous page",
        name_zh: "上一个页面",
        defaults: &[DefaultKey::ModifierAlt("[")],
    },
    ActionSpec {
        id: "text.size",
        context: Context::Shell,
        name_en: "Interface text size",
        name_zh: "界面文字大小",
        defaults: &[DefaultKey::Modifier("shift-=")],
    },
    ActionSpec {
        id: "shell.new",
        context: Context::Shell,
        name_en: "New local shell",
        name_zh: "新建本地 Shell",
        defaults: &[DefaultKey::NewShell],
    },
    ActionSpec {
        id: "window.new",
        context: Context::Shell,
        name_en: "New window",
        name_zh: "新建窗口",
        defaults: &[DefaultKey::NewWindow],
    },
    ActionSpec {
        id: "language.toggle",
        context: Context::OutsideTerminal,
        name_en: "Switch language",
        name_zh: "切换界面语言",
        defaults: &[],
    },
    ActionSpec {
        id: "notice.dismiss",
        context: Context::OutsideTerminal,
        name_en: "Dismiss notice or menu",
        name_zh: "关闭提示或菜单",
        defaults: &[DefaultKey::Literal("escape")],
    },
    ActionSpec {
        id: "palette.open",
        context: Context::Shell,
        name_en: "Command palette",
        name_zh: "命令面板",
        defaults: &[DefaultKey::Palette],
    },
    ActionSpec {
        id: "palette.open_outside",
        context: Context::OutsideTerminal,
        name_en: "Command palette (outside terminal)",
        name_zh: "命令面板（终端外）",
        defaults: &[DefaultKey::PaletteOutside],
    },
    ActionSpec {
        id: "tab.close",
        context: Context::Shell,
        name_en: "Close current session",
        name_zh: "关闭当前会话",
        defaults: &[DefaultKey::CloseSession],
    },
    ActionSpec {
        id: "session.reconnect",
        context: Context::Shell,
        name_en: "Reconnect the current pane",
        name_zh: "重新连接当前窗格",
        // Shifted like the other window keys: Ctrl+R is the shell's history search.
        defaults: &[DefaultKey::Modifier("shift-r")],
    },
    ActionSpec {
        id: "tab.next",
        context: Context::Shell,
        name_en: "Next tab",
        name_zh: "下一个标签",
        defaults: &[DefaultKey::NextTab],
    },
    ActionSpec {
        id: "tab.previous",
        context: Context::Shell,
        name_en: "Previous tab",
        name_zh: "上一个标签",
        defaults: &[DefaultKey::PreviousTab],
    },
    ActionSpec {
        id: "tabs.overview",
        context: Context::Shell,
        name_en: "All tabs overview",
        name_zh: "全部标签页总览",
        defaults: &[DefaultKey::Modifier("shift-a")],
    },
    // The keyboard's way onto the tab strip (R2). Tab itself stays with the terminal,
    // so the strip is reached by a chord of the Alt+Shift family the tab and pane
    // moves already use; from there the arrows walk the tabs and Escape goes back.
    ActionSpec {
        id: "tabs.focus_strip",
        context: Context::Shell,
        name_en: "Move the keyboard to the tab strip",
        name_zh: "键盘移到标签栏",
        defaults: &[DefaultKey::Literal("alt-shift-t")],
    },
    ActionSpec {
        id: "tab.move-left",
        context: Context::Shell,
        name_en: "Move tab left",
        name_zh: "标签左移",
        defaults: &[DefaultKey::Literal("alt-shift-,")],
    },
    ActionSpec {
        id: "tab.move-right",
        context: Context::Shell,
        name_en: "Move tab right",
        name_zh: "标签右移",
        defaults: &[DefaultKey::Literal("alt-shift-.")],
    },
    ActionSpec {
        id: "tab.select.1",
        context: Context::Shell,
        name_en: "Go to tab 1",
        name_zh: "跳到标签 1",
        defaults: &[DefaultKey::TabJump(1)],
    },
    ActionSpec {
        id: "tab.select.2",
        context: Context::Shell,
        name_en: "Go to tab 2",
        name_zh: "跳到标签 2",
        defaults: &[DefaultKey::TabJump(2)],
    },
    ActionSpec {
        id: "tab.select.3",
        context: Context::Shell,
        name_en: "Go to tab 3",
        name_zh: "跳到标签 3",
        defaults: &[DefaultKey::TabJump(3)],
    },
    ActionSpec {
        id: "tab.select.4",
        context: Context::Shell,
        name_en: "Go to tab 4",
        name_zh: "跳到标签 4",
        defaults: &[DefaultKey::TabJump(4)],
    },
    ActionSpec {
        id: "tab.select.5",
        context: Context::Shell,
        name_en: "Go to tab 5",
        name_zh: "跳到标签 5",
        defaults: &[DefaultKey::TabJump(5)],
    },
    ActionSpec {
        id: "tab.select.6",
        context: Context::Shell,
        name_en: "Go to tab 6",
        name_zh: "跳到标签 6",
        defaults: &[DefaultKey::TabJump(6)],
    },
    ActionSpec {
        id: "tab.select.7",
        context: Context::Shell,
        name_en: "Go to tab 7",
        name_zh: "跳到标签 7",
        defaults: &[DefaultKey::TabJump(7)],
    },
    ActionSpec {
        id: "tab.select.8",
        context: Context::Shell,
        name_en: "Go to tab 8",
        name_zh: "跳到标签 8",
        defaults: &[DefaultKey::TabJump(8)],
    },
    ActionSpec {
        id: "tab.select.9",
        context: Context::Shell,
        name_en: "Go to the last tab",
        name_zh: "跳到最后一个标签",
        defaults: &[DefaultKey::TabJump(9)],
    },
    ActionSpec {
        id: "sidebar.toggle",
        context: Context::Shell,
        name_en: "Collapse or expand the sidebar",
        name_zh: "折叠或展开侧栏",
        defaults: &[DefaultKey::Modifier("b")],
    },
    ActionSpec {
        id: "drawer.toggle",
        context: Context::Shell,
        name_en: "Toggle bottom workbench drawer",
        name_zh: "切换底部工作抽屉",
        defaults: &[DefaultKey::Modifier("j")],
    },
    ActionSpec {
        id: "view.focus",
        context: Context::Shell,
        name_en: "Toggle focus mode",
        name_zh: "切换专注视图",
        defaults: &[DefaultKey::Literal("alt-shift-f")],
    },
    ActionSpec {
        id: "pane.split-right",
        context: Context::Shell,
        name_en: "Split pane to the right",
        name_zh: "向右拆分窗格",
        defaults: &[DefaultKey::SplitRight],
    },
    ActionSpec {
        id: "pane.split-down",
        context: Context::Shell,
        name_en: "Split pane downwards",
        name_zh: "向下拆分窗格",
        defaults: &[DefaultKey::SplitDown],
    },
    ActionSpec {
        id: "pane.zoom",
        context: Context::Shell,
        name_en: "Zoom the pane",
        name_zh: "缩放窗格",
        defaults: &[DefaultKey::Literal("alt-shift-z")],
    },
    ActionSpec {
        id: "broadcast.toggle",
        context: Context::Shell,
        name_en: "Start or stop broadcast input",
        name_zh: "开启或关闭广播输入",
        // Shell-wide, so it is pressed from inside a terminal; the platform modifier
        // with Alt is a combination no shell program reads on its own (R1).
        defaults: &[DefaultKey::ModifierAlt("b")],
    },
    ActionSpec {
        id: "pane.focus-left",
        context: Context::Shell,
        name_en: "Focus the pane on the left",
        name_zh: "焦点移到左侧窗格",
        defaults: &[DefaultKey::ModifierAlt("left")],
    },
    ActionSpec {
        id: "pane.focus-right",
        context: Context::Shell,
        name_en: "Focus the pane on the right",
        name_zh: "焦点移到右侧窗格",
        defaults: &[DefaultKey::ModifierAlt("right")],
    },
    ActionSpec {
        id: "pane.focus-up",
        context: Context::Shell,
        name_en: "Focus the pane above",
        name_zh: "焦点移到上方窗格",
        defaults: &[DefaultKey::ModifierAlt("up")],
    },
    ActionSpec {
        id: "pane.focus-down",
        context: Context::Shell,
        name_en: "Focus the pane below",
        name_zh: "焦点移到下方窗格",
        defaults: &[DefaultKey::ModifierAlt("down")],
    },
    ActionSpec {
        id: "pane.resize-left",
        context: Context::Shell,
        name_en: "Resize the pane to the left",
        name_zh: "向左调整窗格大小",
        defaults: &[DefaultKey::Literal("alt-shift-left")],
    },
    ActionSpec {
        id: "pane.resize-right",
        context: Context::Shell,
        name_en: "Resize the pane to the right",
        name_zh: "向右调整窗格大小",
        defaults: &[DefaultKey::Literal("alt-shift-right")],
    },
    ActionSpec {
        id: "pane.resize-up",
        context: Context::Shell,
        name_en: "Resize the pane upwards",
        name_zh: "向上调整窗格大小",
        defaults: &[DefaultKey::Literal("alt-shift-up")],
    },
    ActionSpec {
        id: "pane.resize-down",
        context: Context::Shell,
        name_en: "Resize the pane downwards",
        name_zh: "向下调整窗格大小",
        defaults: &[DefaultKey::Literal("alt-shift-down")],
    },
    ActionSpec {
        id: "pane.move-left",
        context: Context::Shell,
        name_en: "Move the pane left",
        name_zh: "窗格左移",
        defaults: &[DefaultKey::ModifierAltShift("left")],
    },
    ActionSpec {
        id: "pane.move-right",
        context: Context::Shell,
        name_en: "Move the pane right",
        name_zh: "窗格右移",
        defaults: &[DefaultKey::ModifierAltShift("right")],
    },
    ActionSpec {
        id: "pane.move-up",
        context: Context::Shell,
        name_en: "Move the pane up",
        name_zh: "窗格上移",
        defaults: &[DefaultKey::ModifierAltShift("up")],
    },
    ActionSpec {
        id: "pane.move-down",
        context: Context::Shell,
        name_en: "Move the pane down",
        name_zh: "窗格下移",
        defaults: &[DefaultKey::ModifierAltShift("down")],
    },
    ActionSpec {
        id: "files.upload",
        context: Context::Shell,
        name_en: "Upload a file to the server",
        name_zh: "上传文件到服务器",
        defaults: &[DefaultKey::Modifier("shift-u")],
    },
    ActionSpec {
        id: "files.download",
        context: Context::Shell,
        name_en: "Download a file from the server",
        name_zh: "从服务器下载文件",
        defaults: &[DefaultKey::Modifier("shift-d")],
    },
    ActionSpec {
        id: "ai.toggle_panel",
        context: Context::Shell,
        name_en: "Toggle AI assistant panel",
        name_zh: "切换 AI 助手面板",
        defaults: &[DefaultKey::Modifier("shift-i")],
    },
    ActionSpec {
        id: "ai.ask_selection",
        context: Context::Shell,
        name_en: "Ask AI about selection",
        name_zh: "附带选区询问 AI",
        defaults: &[DefaultKey::Modifier("shift-l")],
    },
    ActionSpec {
        id: "notes.toggle_panel",
        context: Context::Shell,
        name_en: "Toggle Runbook notes panel",
        name_zh: "切换运维笔记面板",
        defaults: &[DefaultKey::Modifier("shift-n")],
    },
    ActionSpec {
        id: "notes.new",
        context: Context::Shell,
        name_en: "New Runbook note",
        name_zh: "新建运维笔记",
        defaults: &[DefaultKey::Literal("alt-shift-n")],
    },
    ActionSpec {
        id: "notes.toggle_preview",
        context: Context::OutsideTerminal,
        name_en: "Toggle note editor preview",
        name_zh: "切换笔记编辑预览",
        defaults: &[DefaultKey::Modifier("shift-e")],
    },
    ActionSpec {
        id: "monitor.toggle_panel",
        context: Context::Shell,
        name_en: "Toggle monitor panel",
        name_zh: "切换监控面板",
        // Uses the Mod+Alt family (matching nav.ai, nav.notes, broadcast.toggle)
        // because Mod+Shift+M is already bound to terminal.context_menu.
        defaults: &[DefaultKey::ModifierAlt("m")],
    },
    ActionSpec {
        id: "mcp.approval_focus",
        context: Context::Shell,
        name_en: "Cycle workbench focus / MCP approval",
        name_zh: "循环工作台焦点 / 待审审批",
        defaults: &[DefaultKey::Literal("f6")],
    },
    ActionSpec {
        id: "mcp.approval_focus_prev",
        context: Context::Shell,
        name_en: "Cycle workbench focus backward / MCP approval",
        name_zh: "反向循环工作台焦点 / 待审审批",
        defaults: &[DefaultKey::Literal("shift-f6")],
    },
    ActionSpec {
        id: "history.open",
        context: Context::Shell,
        name_en: "Command history search",
        name_zh: "搜索命令历史",
        defaults: &[DefaultKey::Modifier("shift-h")],
    },
    ActionSpec {
        id: "terminal.search",
        context: Context::Terminal,
        name_en: "Search this terminal",
        name_zh: "搜索当前终端",
        defaults: &[DefaultKey::Search],
    },
    ActionSpec {
        id: "terminal.copy",
        context: Context::Terminal,
        name_en: "Copy the selection",
        name_zh: "复制选中内容",
        defaults: &[DefaultKey::Modifier("c")],
    },
    ActionSpec {
        id: "terminal.paste",
        context: Context::Terminal,
        name_en: "Paste into the terminal",
        name_zh: "粘贴到终端",
        defaults: &[DefaultKey::Modifier("v")],
    },
    ActionSpec {
        id: "terminal.jump_bottom",
        context: Context::Terminal,
        name_en: "Jump to the bottom",
        name_zh: "回到底部",
        defaults: &[DefaultKey::JumpBottom],
    },
    ActionSpec {
        id: "terminal.context_menu",
        context: Context::Terminal,
        name_en: "Open the context menu",
        name_zh: "打开上下文菜单",
        defaults: &[DefaultKey::Modifier("shift-m")],
    },
    ActionSpec {
        id: "terminal.tools_menu",
        context: Context::Terminal,
        name_en: "Open the more menu",
        name_zh: "打开更多菜单",
        defaults: &[DefaultKey::Modifier("shift-.")],
    },
    ActionSpec {
        id: "terminal.focus_blocks",
        context: Context::Terminal,
        name_en: "Focus the command blocks",
        name_zh: "键盘进入命令块面板",
        defaults: &[DefaultKey::Modifier("shift-b")],
    },
    // Generate a command from a sentence at the prompt (R3): Cmd+I on macOS, Ctrl+I
    // elsewhere. Where it cannot open - the assistant is off, a full-screen program
    // owns the screen - the chord falls through to the program untouched, so Ctrl+I
    // still reaches the shell as the Tab it encodes.
    ActionSpec {
        id: "terminal.inline_ai",
        context: Context::Terminal,
        name_en: "Generate a command with AI",
        name_zh: "用 AI 生成命令",
        defaults: &[DefaultKey::Modifier("i")],
    },
    // The terminal's own font size uses Cmd/Ctrl+=, Cmd/Ctrl+- and Cmd/Ctrl+0, matching
    // muscle memory across terminals; whole-app UI zoom lives on Cmd/Ctrl+Shift+= (R6).
    ActionSpec {
        id: "terminal.font_increase",
        context: Context::Terminal,
        name_en: "Larger terminal text",
        name_zh: "增大终端字号",
        defaults: &[DefaultKey::Modifier("=")],
    },
    ActionSpec {
        id: "terminal.font_decrease",
        context: Context::Terminal,
        name_en: "Smaller terminal text",
        name_zh: "减小终端字号",
        defaults: &[DefaultKey::Modifier("-")],
    },
    ActionSpec {
        id: "terminal.font_reset",
        context: Context::Terminal,
        name_en: "Reset terminal text size",
        name_zh: "恢复终端默认字号",
        defaults: &[DefaultKey::Modifier("0")],
    },
];

/// The catalogue entry with this identifier.
#[must_use]
pub fn action(id: &str) -> Option<&'static ActionSpec> {
    ACTIONS.iter().find(|spec| spec.id == id)
}

/// Position of an action in [`ACTIONS`].
fn index_of(id: &str) -> Option<usize> {
    ACTIONS.iter().position(|spec| spec.id == id)
}

/// The catalogue entry that a page's number shortcut belongs to.
#[must_use]
pub fn page_action(destination: Destination) -> Option<&'static ActionSpec> {
    let id = match destination {
        Destination::LocalShells => "nav.local",
        Destination::Hosts => "nav.hosts",
        Destination::Settings => "nav.settings",
        Destination::Ai => "nav.ai",
        Destination::Notes => "nav.notes",
        Destination::Sessions
        | Destination::Transfers
        | Destination::Forwards
        | Destination::Monitor
        | Destination::Batch
        | Destination::Logs => return None,
    };
    action(id)
}

/// The catalogue entry for jumping to a tab by its one-based position.
#[must_use]
pub fn tab_jump_action(number: usize) -> Option<&'static ActionSpec> {
    action(&format!("tab.select.{number}"))
}

/// Why a binding could not be applied. Every variant is something the user can read
/// and, in the settings page, act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A saved binding names an action this build no longer has.
    UnknownAction(String),
    /// A saved binding was made in a context that action no longer uses.
    ContextChanged(String),
    /// A saved or captured keystroke is not a combination GPUI can bind.
    InvalidKeystroke(String),
    /// Two actions would answer the same key in contexts that can hold at once.
    Conflict {
        /// The contested keystroke, in the GPUI keymap syntax.
        keystroke: String,
        /// Identifier of the first action.
        first: &'static str,
        /// Identifier of the second action.
        second: &'static str,
    },
    /// A captured combination carries no modifier, so it would take a typed key away
    /// from the terminal program.
    NeedsModifier(String),
    /// The preferences file could not be read at all.
    UnreadablePreferences,
}

impl Problem {
    /// The problem in the current language.
    #[must_use]
    pub fn text(&self, locale: Locale, platform: Platform) -> String {
        let name = |id: &str| {
            action(id).map_or_else(|| id.to_owned(), |spec| spec.name(locale).to_owned())
        };
        match (self, locale) {
            (Self::UnknownAction(id), Locale::English) => {
                format!("A saved shortcut names an action this build does not have ({id})")
            }
            (Self::UnknownAction(id), Locale::Chinese) => {
                format!("保存的快捷键指向本版本没有的动作（{id}）")
            }
            (Self::ContextChanged(id), Locale::English) => {
                format!(
                    "A saved shortcut for {} was made in a different place",
                    name(id)
                )
            }
            (Self::ContextChanged(id), Locale::Chinese) => {
                format!("「{}」保存的快捷键来自另一个输入位置", name(id))
            }
            (Self::InvalidKeystroke(keystroke), Locale::English) => {
                format!("{keystroke} is not a key combination this window can bind")
            }
            (Self::InvalidKeystroke(keystroke), Locale::Chinese) => {
                format!("「{keystroke}」不是本窗口能绑定的组合键")
            }
            (
                Self::Conflict {
                    keystroke,
                    first,
                    second,
                },
                Locale::English,
            ) => format!(
                "{} is used by both {} and {}",
                keystroke_label(keystroke, platform),
                name(first),
                name(second)
            ),
            (
                Self::Conflict {
                    keystroke,
                    first,
                    second,
                },
                Locale::Chinese,
            ) => format!(
                "{} 同时用于「{}」和「{}」",
                keystroke_label(keystroke, platform),
                name(first),
                name(second)
            ),
            (Self::NeedsModifier(keystroke), Locale::English) => format!(
                "{} needs Ctrl, Alt or ⌘ so the terminal keeps its own keys",
                keystroke_label(keystroke, platform)
            ),
            (Self::NeedsModifier(keystroke), Locale::Chinese) => format!(
                "{} 必须带上 Ctrl、Alt 或 ⌘，否则终端就收不到自己的按键",
                keystroke_label(keystroke, platform)
            ),
            (Self::UnreadablePreferences, Locale::English) => {
                "The preferences file could not be read, so every shortcut is at its default"
                    .to_owned()
            }
            (Self::UnreadablePreferences, Locale::Chinese) => {
                "偏好文件无法读取，所有快捷键已回到默认".to_owned()
            }
        }
    }
}

/// A keystroke in the canonical spelling this module compares and saves, or `None`
/// when it is not one.
///
/// GPUI writes the platform modifier as `cmd`, `super` or `win` depending on the
/// system it was compiled for. Bindings are saved per platform and compared against
/// each other, so the spelling has to be the same everywhere: `cmd` here, whatever
/// the host, which GPUI parses on every system as the platform modifier.
#[must_use]
pub fn canonical(keystroke: &str) -> Option<String> {
    let parsed = Keystroke::parse(keystroke).ok()?;
    let mut parts: Vec<&str> = Vec::new();
    if parsed.modifiers.function {
        parts.push("fn");
    }
    if parsed.modifiers.control {
        parts.push("ctrl");
    }
    if parsed.modifiers.alt {
        parts.push("alt");
    }
    if parsed.modifiers.platform {
        parts.push("cmd");
    }
    if parsed.modifiers.shift {
        parts.push("shift");
    }
    parts.push(&parsed.key);
    Some(parts.join("-"))
}

/// Whether `key` is a function key (`f1`..`f12`), which no program reads as typed text.
fn is_function_key(key: &str) -> bool {
    matches!(
        key,
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12"
    )
}

/// Whether `keystroke` is a bare `Alt+Arrow` combination commonly used by terminals
/// and shells (readline/zsh/fish) for word or history navigation (R6).
#[must_use]
pub fn is_shell_navigation_key(keystroke: &str) -> bool {
    matches!(keystroke, "alt-left" | "alt-right" | "alt-up" | "alt-down")
}

/// Whether a combination may be bound to an action at all.
///
/// A binding without Ctrl, Alt or ⌘ would take a key a program needs, which is the
/// one thing the catalogue promises never to do. Function keys are the exception:
/// nothing types them as text.
#[must_use]
pub fn is_bindable(keystroke: &str) -> bool {
    let Some(parsed) = Keystroke::parse(keystroke).ok() else {
        return false;
    };
    let modifiers = &parsed.modifiers;
    if modifiers.control
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
        || is_function_key(parsed.key.as_str())
    {
        return true;
    }
    // Escape alone is the window's own "close what floats"; it is a default binding
    // and stays reachable, but a new plain key is not accepted.
    parsed.key == "escape" && !modifiers.shift
}

/// Cached default keystroke lists for one platform, computed once per process so
/// per-frame checks (`is_default`, `custom_count`, `overrides`) do not allocate
/// temporary vectors for all catalogue actions on every render.
fn default_bindings_for(platform: Platform) -> &'static [Vec<String>] {
    use std::sync::OnceLock;
    static MACOS: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    static WINDOWS: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    static LINUX: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    let slot = match platform {
        Platform::MacOs => &MACOS,
        Platform::Windows => &WINDOWS,
        Platform::Linux => &LINUX,
    };
    slot.get_or_init(|| {
        ACTIONS
            .iter()
            .map(|spec| spec.default_keystrokes(platform))
            .collect()
    })
}

/// The bindings in force: the catalogue's defaults with the user's changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    platform: Platform,
    /// One entry per [`ACTIONS`] entry, holding that action's keystrokes.
    bindings: Vec<Vec<String>>,
}

impl Keymap {
    /// Every action at its default, which is what a fresh install and a damaged
    /// preferences file both get.
    #[must_use]
    pub fn defaults(platform: Platform) -> Self {
        Self {
            platform,
            bindings: default_bindings_for(platform).to_vec(),
        }
    }

    /// The platform these bindings were made on.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The saved bindings laid over the defaults, using resilient per-entry resolution
    /// so one stale, unknown, or conflicting saved binding never discards the rest of
    /// the user's custom overrides (R6).
    #[must_use]
    pub fn resolve(
        platform: Platform,
        saved: Option<&KeymapPreferences>,
    ) -> (Self, Option<Problem>) {
        let defaults = Self::defaults(platform);
        let Some(saved) = saved else {
            return (defaults, None);
        };
        let entries = saved.for_platform(platform.id());
        if entries.is_empty() {
            return (defaults, None);
        }
        let mut first_problem: Option<Problem> = None;
        let mut record = |problem: Problem| {
            if first_problem.is_none() {
                first_problem = Some(problem);
            }
        };
        // Step 1: validate each saved entry independently; skip malformed or stale
        // entries while keeping all other valid user choices.
        let mut accepted: Vec<(usize, &'static ActionSpec, Vec<String>)> = Vec::new();
        for entry in entries {
            let Some(spec) = action(&entry.action) else {
                record(Problem::UnknownAction(entry.action.clone()));
                continue;
            };
            if Context::from_id(&entry.context) != Some(spec.context) {
                record(Problem::ContextChanged(entry.action.clone()));
                continue;
            }
            let Some(index) = index_of(spec.id) else {
                record(Problem::UnknownAction(entry.action.clone()));
                continue;
            };
            let bindings = match &entry.keystroke {
                None => Vec::new(),
                Some(keystroke) => match canonical(keystroke) {
                    Some(canonical) if is_bindable(&canonical) => vec![canonical],
                    _ => {
                        record(Problem::InvalidKeystroke(keystroke.clone()));
                        continue;
                    }
                },
            };
            if let Some(existing) = accepted.iter_mut().find(|(i, _, _)| *i == index) {
                existing.2 = bindings;
            } else {
                accepted.push((index, spec, bindings));
            }
        }
        // Step 2: detect direct collisions between two user-customized actions and drop
        // only the colliding pair(s) back to defaults, keeping all unrelated overrides.
        let mut rejected_user: std::collections::HashSet<&'static str> =
            std::collections::HashSet::new();
        for (i, (_, spec_a, keys_a)) in accepted.iter().enumerate() {
            if rejected_user.contains(spec_a.id) {
                continue;
            }
            for (_, spec_b, keys_b) in accepted.iter().skip(i + 1) {
                if rejected_user.contains(spec_b.id) || !spec_a.context.overlaps(spec_b.context) {
                    continue;
                }
                if let Some(shared) = keys_a.iter().find(|k| keys_b.contains(k)) {
                    record(Problem::Conflict {
                        keystroke: shared.clone(),
                        first: spec_a.id,
                        second: spec_b.id,
                    });
                    rejected_user.insert(spec_a.id);
                    rejected_user.insert(spec_b.id);
                }
            }
        }
        // Step 3: lay every surviving user override onto the new defaults.
        let mut keymap = defaults.clone();
        let mut user_set: std::collections::HashSet<&'static str> =
            std::collections::HashSet::new();
        for (index, spec, bindings) in accepted {
            if rejected_user.contains(spec.id) {
                continue;
            }
            keymap.bindings[index] = bindings;
            user_set.insert(spec.id);
        }
        // Step 4: a binding the user chose is never sacrificed to a default they never
        // asked for: when a catalogue default collides with a saved user binding, the
        // default steps aside for that keystroke so the user's customization survives.
        for _ in 0..ACTIONS.len() {
            let Some(Problem::Conflict {
                keystroke,
                first,
                second,
            }) = keymap.first_conflict()
            else {
                return (keymap, first_problem);
            };
            let first_user = user_set.contains(first);
            let second_user = user_set.contains(second);
            let default_owner = match (first_user, second_user) {
                (true, false) => Some(second),
                (false, true) => Some(first),
                _ => None,
            };
            let Some(owner) = default_owner else {
                record(Problem::Conflict {
                    keystroke,
                    first,
                    second,
                });
                return (defaults, first_problem);
            };
            if let Some(index) = index_of(owner) {
                keymap.bindings[index].retain(|bound| bound != &keystroke);
            }
        }
        if let Some(conflict) = keymap.first_conflict() {
            record(conflict);
            return (defaults, first_problem);
        }
        (keymap, first_problem)
    }

    /// The saved form of the changes made to the defaults, for this platform.
    ///
    /// One preferences file serves every platform the shell runs on, and this build
    /// only writes its own section. The sections it does not own are carried over from
    /// `saved`, which is what was read: writing a fresh document would erase what a
    /// macOS or Linux build saved. `None` writes a file that holds this platform only.
    #[must_use]
    pub fn to_preferences(&self, saved: Option<&KeymapPreferences>) -> KeymapPreferences {
        let mut preferences = saved.cloned().unwrap_or_default();
        preferences.set_for_platform(self.platform.id(), self.overrides());
        preferences
    }

    /// The actions whose bindings differ from their defaults, including the ones the
    /// user unbound.
    #[must_use]
    pub fn overrides(&self) -> Vec<KeymapEntry> {
        let defaults = default_bindings_for(self.platform);
        let mut entries = Vec::new();
        for (index, spec) in ACTIONS.iter().enumerate() {
            if self.bindings[index] == defaults[index] {
                continue;
            }
            entries.push(KeymapEntry::new(
                spec.id,
                spec.context.id(),
                self.bindings[index].first().cloned(),
            ));
        }
        entries
    }

    /// How many actions differ from their defaults.
    #[must_use]
    pub fn custom_count(&self) -> usize {
        let defaults = default_bindings_for(self.platform);
        self.bindings
            .iter()
            .zip(defaults.iter())
            .filter(|(bound, default)| bound != default)
            .count()
    }

    /// Every keystroke bound to one action, in the order it was bound.
    #[must_use]
    pub fn keystrokes(&self, id: &str) -> &[String] {
        index_of(id)
            .map(|index| self.bindings[index].as_slice())
            .unwrap_or(&[])
    }

    /// The keystroke a hint should show for an action: the first one bound.
    #[must_use]
    pub fn keystroke(&self, id: &str) -> Option<&str> {
        self.keystrokes(id).first().map(String::as_str)
    }

    /// The shortcut a person reads, such as `Ctrl+Shift+P`; `None` when unbound.
    #[must_use]
    pub fn label(&self, id: &str) -> Option<String> {
        self.keystroke(id)
            .map(|keystroke| keystroke_label(keystroke, self.platform))
    }

    /// Every shortcut of the catalogue entry at `index` as a person reads it.
    #[must_use]
    pub fn labels_at(&self, index: usize) -> Vec<String> {
        self.bindings
            .get(index)
            .map(|keys| {
                keys.iter()
                    .map(|keystroke| keystroke_label(keystroke, self.platform))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the action still has exactly its default bindings.
    #[must_use]
    pub fn is_default(&self, id: &str) -> bool {
        index_of(id).is_none_or(|index| self.is_default_at(index))
    }

    /// Whether the catalogue entry at `index` still has its default bindings.
    #[must_use]
    pub fn is_default_at(&self, index: usize) -> bool {
        let defaults = default_bindings_for(self.platform);
        match (self.bindings.get(index), defaults.get(index)) {
            (Some(bound), Some(default)) => bound == default,
            _ => true,
        }
    }

    /// Whether the action has no shortcut at all.
    #[must_use]
    pub fn is_unbound(&self, id: &str) -> bool {
        index_of(id).is_none_or(|index| self.is_unbound_at(index))
    }

    /// Whether the catalogue entry at `index` has no shortcut at all.
    #[must_use]
    pub fn is_unbound_at(&self, index: usize) -> bool {
        self.bindings.get(index).is_none_or(Vec::is_empty)
    }

    /// Returns the first keystroke on `id` that may intercept terminal/shell word or
    /// line navigation (`Alt+Arrow` on a [`Context::Shell`] action), without blocking
    /// or overriding the user's custom binding (R6).
    #[must_use]
    pub fn terminal_conflict_warning(&self, id: &str) -> Option<&str> {
        index_of(id).and_then(|index| self.terminal_conflict_warning_at(index))
    }

    /// Index-based counterpart to [`Self::terminal_conflict_warning`].
    #[must_use]
    pub fn terminal_conflict_warning_at(&self, index: usize) -> Option<&str> {
        let spec = ACTIONS.get(index)?;
        if spec.context != Context::Shell {
            return None;
        }
        self.bindings
            .get(index)?
            .iter()
            .map(String::as_str)
            .find(|keystroke| is_shell_navigation_key(keystroke))
    }

    /// Bitmask of catalogue actions that currently carry a shell-navigation conflict
    /// warning, used to invalidate cached shortcut row heights when a warning appears
    /// or clears.
    #[must_use]
    pub fn shell_warning_mask(&self) -> u128 {
        let mut mask = 0u128;
        for index in 0..ACTIONS.len().min(128) {
            if self.terminal_conflict_warning_at(index).is_some() {
                mask |= 1u128 << index;
            }
        }
        mask
    }

    /// Why `keystroke` cannot be given to `id`, or `None` when it can.
    ///
    /// Only actions whose contexts can be true at the same time collide: the same key
    /// outside a terminal and inside one is two separate bindings, but a shell-wide
    /// binding is resolved before a pane sees the key, so it collides with both.
    #[must_use]
    pub fn problem_with(&self, id: &str, keystroke: &str) -> Option<Problem> {
        let Some(spec) = action(id) else {
            return Some(Problem::UnknownAction(id.to_owned()));
        };
        let Some(candidate) = canonical(keystroke) else {
            return Some(Problem::InvalidKeystroke(keystroke.to_owned()));
        };
        if !is_bindable(&candidate) {
            return Some(Problem::NeedsModifier(candidate));
        }
        for other in ACTIONS {
            if other.id == spec.id || !spec.context.overlaps(other.context) {
                continue;
            }
            if self
                .keystrokes(other.id)
                .iter()
                .any(|bound| bound == &candidate)
            {
                return Some(Problem::Conflict {
                    keystroke: candidate,
                    first: spec.id,
                    second: other.id,
                });
            }
        }
        None
    }

    /// The first pair of actions that answer the same key in overlapping contexts.
    #[must_use]
    pub fn first_conflict(&self) -> Option<Problem> {
        for (index, spec) in ACTIONS.iter().enumerate() {
            for candidate in &self.bindings[index] {
                for other in ACTIONS {
                    if other.id == spec.id || !spec.context.overlaps(other.context) {
                        continue;
                    }
                    if self
                        .keystrokes(other.id)
                        .iter()
                        .any(|bound| bound == candidate)
                    {
                        return Some(Problem::Conflict {
                            keystroke: candidate.clone(),
                            first: spec.id,
                            second: other.id,
                        });
                    }
                }
            }
        }
        None
    }

    /// Gives an action one keystroke, replacing whatever it had.
    ///
    /// # Errors
    ///
    /// Returns why the combination cannot be used; the map is left as it was.
    pub fn set(&mut self, id: &str, keystroke: &str) -> Result<(), Problem> {
        if let Some(problem) = self.problem_with(id, keystroke) {
            return Err(problem);
        }
        let Some(index) = index_of(id) else {
            return Err(Problem::UnknownAction(id.to_owned()));
        };
        let keystroke = canonical(keystroke).unwrap_or_else(|| keystroke.to_owned());
        self.bindings[index] = vec![keystroke];
        Ok(())
    }

    /// Hands an action's keys back, so the terminal program receives them.
    pub fn unbind(&mut self, id: &str) {
        if let Some(index) = index_of(id) {
            self.bindings[index] = Vec::new();
        }
    }

    /// Restores all default combinations together. The user may have unbound
    /// this action and assigned one of its combinations to a different action.
    /// In that case neither binding changes until the conflict is resolved.
    pub fn reset(&mut self, id: &str) -> Result<(), Problem> {
        let Some(index) = index_of(id) else {
            return Err(Problem::UnknownAction(id.to_owned()));
        };
        let defaults = &default_bindings_for(self.platform)[index];
        let previous = std::mem::replace(&mut self.bindings[index], defaults.clone());
        if let Some(problem) = self.first_conflict() {
            self.bindings[index] = previous;
            return Err(problem);
        }
        Ok(())
    }

    /// Returns every action to its default bindings.
    pub fn reset_all(&mut self) {
        *self = Self::defaults(self.platform);
    }

    /// The GPUI bindings of everything currently bound.
    #[must_use]
    pub fn bindings(&self) -> Vec<KeyBinding> {
        let mut bindings = Vec::new();
        for (index, spec) in ACTIONS.iter().enumerate() {
            for keystroke in &self.bindings[index] {
                bindings.push(binding_for(spec, keystroke));
            }
        }
        bindings
    }

    /// The actions the settings page lists for `query`, in catalogue order, paired with
    /// their catalogue indices for O(1) binding lookups while rendering rows.
    #[must_use]
    pub fn matching_indexed(
        &self,
        query: &str,
        locale: Locale,
    ) -> Vec<(usize, &'static ActionSpec)> {
        if query.trim().is_empty() {
            return ACTIONS.iter().enumerate().collect();
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        ACTIONS
            .iter()
            .enumerate()
            .filter(|(index, spec)| {
                let name = format!(
                    "{} {}",
                    spec.name(Locale::English),
                    spec.name(Locale::Chinese)
                )
                .to_lowercase();
                let context = spec.context.label(locale).to_lowercase();
                let keys = self.labels_at(*index).join(" ").to_lowercase();
                let keys = format!("{keys} {}", self.bindings[*index].join(" "));
                words.iter().all(|word| {
                    name.contains(word.as_str())
                        || spec.id.contains(word.as_str())
                        || context.contains(word.as_str())
                        || keys.contains(word.as_str())
                })
            })
            .collect()
    }

    /// The actions the settings page lists for `query`, in catalogue order.
    ///
    /// Every word of the query has to be found in the action's name, its identifier,
    /// its context or one of its shortcuts, so "终端 复制" and "ctrl-c" both
    /// find the same row.
    #[must_use]
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn matching(&self, query: &str, locale: Locale) -> Vec<&'static ActionSpec> {
        self.matching_indexed(query, locale)
            .into_iter()
            .map(|(_, spec)| spec)
            .collect()
    }
}

/// The GPUI binding of one action in one context.
fn binding_for(spec: &'static ActionSpec, keystroke: &str) -> KeyBinding {
    let context = Some(spec.context.predicate());
    match spec.id {
        "nav.local" => KeyBinding::new(keystroke, GoToLocalShells, context),
        "nav.hosts" => KeyBinding::new(keystroke, GoToHosts, context),
        "nav.settings" => KeyBinding::new(keystroke, GoToSettings, context),
        "nav.ai" => KeyBinding::new(keystroke, GoToAi, context),
        "nav.notes" => KeyBinding::new(keystroke, GoToNotes, context),
        "nav.next" => KeyBinding::new(keystroke, NextDestination, context),
        "nav.previous" => KeyBinding::new(keystroke, PreviousDestination, context),
        "text.size" => KeyBinding::new(keystroke, CycleTextSize, context),
        "shell.new" => KeyBinding::new(keystroke, NewLocalShell, context),
        "window.new" => KeyBinding::new(keystroke, NewWindow, context),
        "language.toggle" => KeyBinding::new(keystroke, ToggleLanguage, context),
        "notice.dismiss" => KeyBinding::new(keystroke, DismissNotice, context),
        "palette.open" | "palette.open_outside" => KeyBinding::new(keystroke, OpenPalette, context),
        "tab.close" => KeyBinding::new(keystroke, CloseActiveTab, context),
        "session.reconnect" => KeyBinding::new(keystroke, ReconnectSession, context),
        "tab.next" => KeyBinding::new(keystroke, NextTab, context),
        "tab.previous" => KeyBinding::new(keystroke, PreviousTab, context),
        "tabs.overview" => KeyBinding::new(keystroke, OpenTabsOverview, context),
        "tabs.focus_strip" => KeyBinding::new(keystroke, FocusTabStrip, context),
        "tab.move-left" => KeyBinding::new(keystroke, MoveTabLeft, context),
        "tab.move-right" => KeyBinding::new(keystroke, MoveTabRight, context),
        "tab.select.1" => KeyBinding::new(keystroke, SelectTab1, context),
        "tab.select.2" => KeyBinding::new(keystroke, SelectTab2, context),
        "tab.select.3" => KeyBinding::new(keystroke, SelectTab3, context),
        "tab.select.4" => KeyBinding::new(keystroke, SelectTab4, context),
        "tab.select.5" => KeyBinding::new(keystroke, SelectTab5, context),
        "tab.select.6" => KeyBinding::new(keystroke, SelectTab6, context),
        "tab.select.7" => KeyBinding::new(keystroke, SelectTab7, context),
        "tab.select.8" => KeyBinding::new(keystroke, SelectTab8, context),
        "tab.select.9" => KeyBinding::new(keystroke, SelectTab9, context),
        "sidebar.toggle" => KeyBinding::new(keystroke, ToggleSidebar, context),
        "drawer.toggle" => KeyBinding::new(keystroke, ToggleBottomDrawer, context),
        "view.focus" => KeyBinding::new(keystroke, ToggleFocusMode, context),
        "pane.split-right" => KeyBinding::new(keystroke, SplitPaneRight, context),
        "pane.split-down" => KeyBinding::new(keystroke, SplitPaneDown, context),
        "pane.zoom" => KeyBinding::new(keystroke, ZoomPane, context),
        "broadcast.toggle" => KeyBinding::new(keystroke, ToggleBroadcast, context),
        "pane.focus-left" => KeyBinding::new(keystroke, FocusPaneLeft, context),
        "pane.focus-right" => KeyBinding::new(keystroke, FocusPaneRight, context),
        "pane.focus-up" => KeyBinding::new(keystroke, FocusPaneUp, context),
        "pane.focus-down" => KeyBinding::new(keystroke, FocusPaneDown, context),
        "pane.resize-left" => KeyBinding::new(keystroke, ResizePaneLeft, context),
        "pane.resize-right" => KeyBinding::new(keystroke, ResizePaneRight, context),
        "pane.resize-up" => KeyBinding::new(keystroke, ResizePaneUp, context),
        "pane.resize-down" => KeyBinding::new(keystroke, ResizePaneDown, context),
        "pane.move-left" => KeyBinding::new(keystroke, MovePaneLeft, context),
        "pane.move-right" => KeyBinding::new(keystroke, MovePaneRight, context),
        "pane.move-up" => KeyBinding::new(keystroke, MovePaneUp, context),
        "pane.move-down" => KeyBinding::new(keystroke, MovePaneDown, context),
        "files.upload" => KeyBinding::new(keystroke, FilesUpload, context),
        "files.download" => KeyBinding::new(keystroke, FilesDownload, context),
        "ai.toggle_panel" => KeyBinding::new(keystroke, AiTogglePanel, context),
        "ai.ask_selection" => KeyBinding::new(keystroke, AiAskSelection, context),
        "notes.toggle_panel" => KeyBinding::new(keystroke, NotesTogglePanel, context),
        "notes.new" => KeyBinding::new(keystroke, NotesNew, context),
        "notes.toggle_preview" => KeyBinding::new(keystroke, NotesTogglePreview, context),
        "monitor.toggle_panel" => KeyBinding::new(keystroke, MonitorTogglePanel, context),
        "mcp.approval_focus" => KeyBinding::new(keystroke, McpApprovalFocus, context),
        "mcp.approval_focus_prev" => KeyBinding::new(keystroke, McpApprovalFocusPrev, context),
        "history.open" => KeyBinding::new(keystroke, OpenCommandHistory, context),
        "terminal.search" => KeyBinding::new(keystroke, TerminalSearch, context),
        "terminal.copy" => KeyBinding::new(keystroke, TerminalCopy, context),
        "terminal.paste" => KeyBinding::new(keystroke, TerminalPaste, context),
        "terminal.jump_bottom" => KeyBinding::new(keystroke, TerminalJumpBottom, context),
        "terminal.context_menu" => KeyBinding::new(keystroke, TerminalContextMenu, context),
        "terminal.tools_menu" => KeyBinding::new(keystroke, TerminalToolsMenu, context),
        "terminal.focus_blocks" => KeyBinding::new(keystroke, TerminalFocusBlocks, context),
        "terminal.inline_ai" => KeyBinding::new(keystroke, TerminalInlineAi, context),
        "terminal.font_increase" => KeyBinding::new(keystroke, TerminalFontIncrease, context),
        "terminal.font_decrease" => KeyBinding::new(keystroke, TerminalFontDecrease, context),
        "terminal.font_reset" => KeyBinding::new(keystroke, TerminalFontReset, context),
        // The catalogue and this match are kept in step by a test; an unknown
        // identifier would be a programming error, not a user's.
        other => unreachable!("no action is bound under {other}"),
    }
}

/// One keystroke as a person reads it: `Ctrl+Shift+P`, `⇧⌘P`, `Alt+←`.
#[must_use]
pub fn keystroke_label(keystroke: &str, platform: Platform) -> String {
    let (modifiers, key) = split_keystroke(keystroke);
    let key = key_label(key);
    if modifiers.is_empty() {
        return key;
    }
    match platform {
        Platform::MacOs => {
            let mut label = String::new();
            for modifier in ["control", "alt", "shift", "cmd"] {
                if modifiers.contains(&modifier) {
                    label.push_str(match modifier {
                        "control" => "\u{2303}",
                        "alt" => "\u{2325}",
                        "shift" => "\u{21e7}",
                        _ => "\u{2318}",
                    });
                }
            }
            label.push_str(&key);
            label
        }
        Platform::Windows | Platform::Linux => {
            let mut parts: Vec<&str> = Vec::new();
            for modifier in ["control", "alt", "shift", "cmd"] {
                if modifiers.contains(&modifier) {
                    parts.push(match modifier {
                        "control" => "Ctrl",
                        "alt" => "Alt",
                        "shift" => "Shift",
                        _ => "Win",
                    });
                }
            }
            parts.push(&key);
            parts.join("+")
        }
    }
}

/// Splits a keystroke into its modifiers and the key that is pressed.
fn split_keystroke(keystroke: &str) -> (Vec<&str>, &str) {
    let mut modifiers = Vec::new();
    let mut rest = keystroke;
    while let Some((head, tail)) = rest.split_once('-') {
        let name = match head {
            "ctrl" | "control" => "control",
            "alt" => "alt",
            "shift" => "shift",
            "cmd" | "platform" | "super" | "win" => "cmd",
            "fn" | "function" => "function",
            _ => break,
        };
        modifiers.push(name);
        rest = tail;
    }
    (modifiers, rest)
}

/// The readable name of the key itself.
fn key_label(key: &str) -> String {
    match key {
        "escape" => "Esc".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "enter" => "Enter".to_owned(),
        "left" => "\u{2190}".to_owned(),
        "right" => "\u{2192}".to_owned(),
        "up" => "\u{2191}".to_owned(),
        "down" => "\u{2193}".to_owned(),
        single if single.chars().count() == 1 => single.to_uppercase(),
        word => {
            let mut letters = word.chars();
            match letters.next() {
                Some(first) => first.to_uppercase().collect::<String>() + letters.as_str(),
                None => String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORMS: [Platform; 3] = [Platform::Windows, Platform::MacOs, Platform::Linux];

    #[test]
    fn the_language_shortcut_is_unbound_by_default_and_rebindable() {
        // R5: release Cmd/Ctrl+L from low-frequency language switching by default while
        // keeping the action rebindable in OutsideTerminal.
        for platform in PLATFORMS {
            let mut keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.keystroke("language.toggle"),
                None,
                "language.toggle is unbound by default on {platform:?}"
            );
            assert!(
                ACTIONS.iter().all(|spec| {
                    let chord = format!("{}-l", platform.keystroke_modifier());
                    !keymap.keystrokes(spec.id).iter().any(|k| k == &chord)
                }),
                "Cmd/Ctrl+L is released on {platform:?}"
            );
            let custom = format!("{}-l", platform.keystroke_modifier());
            assert_eq!(keymap.set("language.toggle", &custom), Ok(()));
            assert_eq!(keymap.keystroke("language.toggle"), Some(custom.as_str()));
        }
    }

    #[test]
    fn command_palette_cmd_k_macos_and_ctrl_k_outside_terminal_win_linux() {
        let mac = Keymap::defaults(Platform::MacOs);
        assert_eq!(mac.first_conflict(), None);
        assert_eq!(
            mac.keystrokes("palette.open"),
            &["cmd-shift-p".to_owned(), "cmd-k".to_owned()]
        );
        assert!(mac.keystrokes("palette.open_outside").is_empty());

        for platform in [Platform::Windows, Platform::Linux] {
            let keymap = Keymap::defaults(platform);
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
            assert_eq!(
                keymap.keystrokes("palette.open"),
                &["ctrl-shift-p".to_owned()]
            );
            assert_eq!(
                keymap.keystrokes("palette.open_outside"),
                &["ctrl-k".to_owned()]
            );
            let spec = action("palette.open_outside").expect("palette.open_outside");
            assert_eq!(spec.context, Context::OutsideTerminal);
            // Verify ctrl-k is NEVER bound in Shell or Terminal contexts (R10).
            assert!(
                ACTIONS
                    .iter()
                    .filter(|s| s.context != Context::OutsideTerminal)
                    .all(|s| !keymap.keystrokes(s.id).iter().any(|k| k == "ctrl-k")),
                "ctrl-k must stay free inside terminals on {platform:?}"
            );
        }
    }

    #[test]
    fn monitor_and_platform_split_defaults_respect_user_overrides() {
        for (platform, monitor_key, split_r, split_d) in [
            (Platform::MacOs, "alt-cmd-m", "cmd-d", "alt-cmd-d"),
            (
                Platform::Windows,
                "ctrl-alt-m",
                "alt-shift-=",
                "alt-shift--",
            ),
            (Platform::Linux, "ctrl-alt-m", "alt-shift-=", "alt-shift--"),
        ] {
            let keymap = Keymap::defaults(platform);
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
            assert_eq!(
                keymap.keystroke("monitor.toggle_panel"),
                Some(monitor_key),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("pane.split-right"),
                Some(split_r),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("pane.split-down"),
                Some(split_d),
                "{platform:?}"
            );
        }
        // User override occupying the new default survives while the new default steps aside.
        let saved = KeymapPreferences {
            windows: vec![KeymapEntry::new(
                "palette.open",
                "shell",
                Some("ctrl-alt-m".to_owned()),
            )],
            macos: vec![KeymapEntry::new(
                "palette.open",
                "shell",
                Some("cmd-d".to_owned()),
            )],
            linux: Vec::new(),
        };
        let (win_map, win_prob) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(win_prob, None);
        assert_eq!(win_map.keystroke("palette.open"), Some("ctrl-alt-m"));
        assert!(win_map.is_unbound("monitor.toggle_panel"));

        let (mac_map, mac_prob) = Keymap::resolve(Platform::MacOs, Some(&saved));
        assert_eq!(mac_prob, None);
        assert_eq!(mac_map.keystroke("palette.open"), Some("cmd-d"));
        assert_eq!(
            mac_map.keystrokes("pane.split-right"),
            &["alt-shift-=".to_owned()]
        );
    }

    #[test]
    fn every_action_has_a_unique_identifier_and_two_names() {
        let mut ids: Vec<&str> = ACTIONS.iter().map(|spec| spec.id).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "two actions share an identifier");
        for spec in ACTIONS {
            assert!(
                !spec.name_en.trim().is_empty(),
                "{} has no English name",
                spec.id
            );
            assert!(
                !spec.name_zh.trim().is_empty(),
                "{} has no Chinese name",
                spec.id
            );
            assert_ne!(
                spec.name_en, spec.name_zh,
                "{} is not translated: the Chinese table is a copy",
                spec.id
            );
            assert!(
                spec.name_zh
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{} has no Chinese characters",
                spec.id
            );
        }
    }

    #[test]
    fn every_default_is_a_keystroke_this_window_can_bind() {
        for platform in PLATFORMS {
            for spec in ACTIONS {
                for keystroke in spec.default_keystrokes(platform) {
                    assert_eq!(
                        canonical(&keystroke).as_deref(),
                        Some(keystroke.as_str()),
                        "{} on {platform:?} does not parse back: {keystroke}",
                        spec.id
                    );
                    assert!(
                        is_bindable(&keystroke),
                        "{} on {platform:?} would take a typed key: {keystroke}",
                        spec.id
                    );
                }
            }
        }
    }

    #[test]
    fn the_defaults_do_not_collide_with_each_other() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.first_conflict(),
                None,
                "the defaults collide on {platform:?}"
            );
        }
    }

    #[test]
    fn every_catalogue_entry_builds_a_binding_and_nothing_else_does() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            let expected: usize = ACTIONS
                .iter()
                .map(|spec| spec.default_keystrokes(platform).len())
                .sum();
            assert_eq!(keymap.bindings().len(), expected);
            assert!(
                index_of("terminal.search").is_some() && index_of("nope").is_none(),
                "the catalogue is addressable by identifier"
            );
        }
    }

    #[test]
    fn a_saved_binding_replaces_the_default_and_survives_a_round_trip() {
        let mut keymap = Keymap::defaults(Platform::Windows);
        assert!(keymap.is_default("palette.open"));
        keymap
            .set("palette.open", "ctrl-alt-p")
            .expect("a free combination");
        assert_eq!(keymap.keystroke("palette.open"), Some("ctrl-alt-p"));
        assert_eq!(keymap.label("palette.open").as_deref(), Some("Ctrl+Alt+P"));
        assert!(!keymap.is_default("palette.open"));
        assert_eq!(keymap.custom_count(), 1);

        let saved = keymap.to_preferences(None);
        let (restored, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(problem, None);
        assert_eq!(restored, keymap, "a restart keeps the change");
        assert_eq!(restored.keystroke("palette.open"), Some("ctrl-alt-p"));
        assert_eq!(
            restored.keystroke("nav.hosts"),
            Keymap::defaults(Platform::Windows).keystroke("nav.hosts"),
            "the actions the user did not touch keep their defaults"
        );
    }

    #[test]
    fn another_platforms_bindings_are_not_applied() {
        let mut keymap = Keymap::defaults(Platform::MacOs);
        keymap
            .set("palette.open", "cmd-alt-p")
            .expect("a free combination");
        let saved = keymap.to_preferences(None);
        let (windows, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(problem, None);
        assert_eq!(windows, Keymap::defaults(Platform::Windows));
    }

    #[test]
    fn unbinding_hands_the_key_back_and_is_saved_as_an_unbound_action() {
        let mut keymap = Keymap::defaults(Platform::Windows);
        keymap.unbind("terminal.copy");
        assert!(keymap.is_unbound("terminal.copy"));
        assert_eq!(keymap.keystroke("terminal.copy"), None);
        assert_eq!(keymap.label("terminal.copy"), None);

        let saved = keymap.to_preferences(None);
        assert_eq!(
            saved.windows.len(),
            1,
            "only the changed action is written down"
        );
        assert_eq!(saved.windows[0].action, "terminal.copy");
        assert_eq!(saved.windows[0].keystroke, None);
        let (restored, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(problem, None);
        assert!(restored.is_unbound("terminal.copy"));

        keymap.reset("terminal.copy").expect("default available");
        assert!(keymap.is_default("terminal.copy"));
        assert_eq!(keymap.custom_count(), 0);
    }

    #[test]
    fn two_actions_in_one_context_may_not_share_a_key() {
        let mut keymap = Keymap::defaults(Platform::Windows);
        let problem = keymap
            .set("palette.open", "ctrl-shift-w")
            .expect_err("the close-session shortcut is taken");
        match problem {
            Problem::Conflict { first, second, .. } => {
                assert_eq!(first, "palette.open");
                assert_eq!(second, "tab.close");
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(
            keymap.keystroke("palette.open"),
            Keymap::defaults(Platform::Windows).keystroke("palette.open"),
            "a refused change leaves the map alone"
        );
    }

    #[test]
    fn restoring_multiple_defaults_never_overwrites_a_reassigned_combination() {
        for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
            let mut map = Keymap::defaults(platform);
            let defaults = map.keystrokes("nav.settings").to_vec();
            let reassigned = defaults.last().expect("default shortcut");
            map.unbind("nav.settings");
            map.set("nav.hosts", reassigned).expect("freed shortcut");
            assert!(matches!(
                map.reset("nav.settings"),
                Err(Problem::Conflict { .. })
            ));
            assert!(map.is_unbound("nav.settings"));
            assert_eq!(map.keystroke("nav.hosts"), Some(reassigned.as_str()));
            assert!(map.first_conflict().is_none());
            map.reset("nav.hosts").expect("release shortcut");
            map.reset("nav.settings").expect("restore shortcuts");
            assert_eq!(map.keystrokes("nav.settings"), defaults);
        }
    }

    #[test]
    fn a_shell_wide_binding_collides_with_a_terminal_one_but_the_two_terminal_contexts_do_not() {
        let mut keymap = Keymap::defaults(Platform::Windows);
        // A terminal binding is resolved after the pane takes the keyboard, which is
        // still inside the shell context.
        assert!(matches!(
            keymap.set("terminal.copy", "ctrl-shift-p"),
            Err(Problem::Conflict { .. })
        ));
        // "Outside a terminal" and "in a terminal" cannot both hold, so the same key
        // may be used for one action of each.
        let search = keymap
            .keystroke("terminal.search")
            .expect("the search shortcut")
            .to_owned();
        keymap
            .set("language.toggle", &search)
            .expect("a terminal key does not clash with one used outside a terminal");
        assert_eq!(keymap.keystroke("language.toggle"), Some(search.as_str()));
    }

    #[test]
    fn a_combination_without_a_modifier_is_refused() {
        let mut keymap = Keymap::defaults(Platform::Windows);
        assert!(matches!(
            keymap.set("palette.open", "p"),
            Err(Problem::NeedsModifier(_))
        ));
        assert!(matches!(
            keymap.set("palette.open", "shift-p"),
            Err(Problem::NeedsModifier(_))
        ));
        assert!(matches!(
            keymap.set("palette.open", "not-a-key"),
            Err(Problem::InvalidKeystroke(_))
        ));
    }

    #[test]
    fn a_saved_set_that_names_an_unknown_action_falls_back_and_says_so() {
        let saved = KeymapPreferences {
            windows: vec![KeymapEntry::new(
                "future.action",
                "shell",
                Some("ctrl-alt-k".to_owned()),
            )],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(keymap, Keymap::defaults(Platform::Windows));
        assert_eq!(
            problem,
            Some(Problem::UnknownAction("future.action".to_owned()))
        );
    }

    #[test]
    fn a_saved_set_from_another_context_or_with_a_bad_key_falls_back() {
        let wrong_context = KeymapPreferences {
            windows: vec![KeymapEntry::new(
                "language.toggle",
                "shell",
                Some("ctrl-alt-k".to_owned()),
            )],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        assert_eq!(
            Keymap::resolve(Platform::Windows, Some(&wrong_context)).1,
            Some(Problem::ContextChanged("language.toggle".to_owned()))
        );

        let bad_key = KeymapPreferences {
            windows: vec![KeymapEntry::new(
                "language.toggle",
                "outside-terminal",
                Some("nope".to_owned()),
            )],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        assert_eq!(
            Keymap::resolve(Platform::Windows, Some(&bad_key)).1,
            Some(Problem::InvalidKeystroke("nope".to_owned()))
        );
    }

    #[test]
    fn a_saved_set_that_collides_is_replaced_by_the_defaults() {
        let saved = KeymapPreferences {
            windows: vec![
                KeymapEntry::new("palette.open", "shell", Some("ctrl-shift-w".to_owned())),
                KeymapEntry::new("tab.close", "shell", Some("ctrl-shift-w".to_owned())),
            ],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(keymap, Keymap::defaults(Platform::Windows));
        assert!(matches!(problem, Some(Problem::Conflict { .. })));
    }

    #[test]
    fn the_search_shortcut_is_the_one_each_platform_writes_it() {
        // R1 asks for Ctrl+Shift+F on Windows and Linux and Cmd+F on macOS: Ctrl+F
        // moves the cursor in a shell, and ⌘F is the find key a Mac user knows.
        for platform in [Platform::Windows, Platform::Linux] {
            let keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.keystroke("terminal.search"),
                Some("ctrl-shift-f"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.label("terminal.search").as_deref(),
                Some("Ctrl+Shift+F")
            );
        }
        let macos = Keymap::defaults(Platform::MacOs);
        assert_eq!(macos.keystroke("terminal.search"), Some("cmd-f"));
        assert_eq!(macos.label("terminal.search").as_deref(), Some("\u{2318}F"));
    }

    #[test]
    fn the_reconnect_shortcut_is_shifted_and_reaches_past_a_terminal() {
        // Ctrl+R is the shell's history search, so only the shifted form is taken, and
        // the reconnect has to work while the ended terminal still has the keyboard.
        let spec = action("session.reconnect").expect("the reconnect is in the catalogue");
        assert_eq!(spec.context, Context::Shell);
        for platform in [Platform::Windows, Platform::Linux] {
            let keymap = Keymap::defaults(platform);
            assert_eq!(keymap.keystroke("session.reconnect"), Some("ctrl-shift-r"));
            assert_eq!(
                keymap.label("session.reconnect").as_deref(),
                Some("Ctrl+Shift+R")
            );
        }
        let macos = Keymap::defaults(Platform::MacOs);
        assert_eq!(macos.keystroke("session.reconnect"), Some("cmd-shift-r"));
    }

    #[test]
    fn saving_one_platform_keeps_what_another_platform_saved() {
        let mut saved = KeymapPreferences::default();
        saved.set_for_platform(
            "macos",
            vec![KeymapEntry::new(
                "terminal.copy",
                "terminal",
                Some("cmd-alt-c".to_owned()),
            )],
        );
        let mut keymap = Keymap::defaults(Platform::Windows);
        keymap
            .set("palette.open", "ctrl-alt-p")
            .expect("a free combination");
        let written = keymap.to_preferences(Some(&saved));
        assert_eq!(
            written.for_platform("macos").len(),
            1,
            "the macOS section is still in the file"
        );
        assert_eq!(written.for_platform("windows").len(), 1);
        assert_eq!(
            written.for_platform("windows")[0].action,
            "palette.open",
            "this platform's own changes are what it writes"
        );
    }

    #[test]
    fn a_shortcut_reads_the_way_each_platform_writes_it() {
        assert_eq!(
            keystroke_label("ctrl-shift-p", Platform::Windows),
            "Ctrl+Shift+P"
        );
        assert_eq!(keystroke_label("cmd-3", Platform::MacOs), "\u{2318}3");
        assert_eq!(
            keystroke_label("cmd-shift-p", Platform::MacOs),
            "\u{21e7}\u{2318}P"
        );
        assert_eq!(
            keystroke_label("ctrl-pagedown", Platform::Linux),
            "Ctrl+PageDown"
        );
        assert_eq!(
            keystroke_label("alt-left", Platform::Windows),
            "Alt+\u{2190}"
        );
        assert_eq!(
            keystroke_label("alt-shift-=", Platform::Windows),
            "Alt+Shift+="
        );
        assert_eq!(keystroke_label("escape", Platform::Windows), "Esc");
    }

    #[test]
    fn the_settings_search_matches_names_identifiers_contexts_and_keys() {
        let keymap = Keymap::defaults(Platform::Windows);
        let english = keymap.matching("copy", Locale::English);
        assert_eq!(english.len(), 1);
        assert_eq!(english[0].id, "terminal.copy");

        let chinese = keymap.matching("复制", Locale::Chinese);
        assert_eq!(chinese.len(), 1);
        assert_eq!(chinese[0].id, "terminal.copy");

        let by_key = keymap.matching("ctrl-shift-f", Locale::English);
        assert_eq!(by_key[0].id, "terminal.search");

        let in_terminal = keymap.matching("终端内", Locale::Chinese);
        assert_eq!(in_terminal.len(), 11, "the eleven terminal actions");

        assert_eq!(
            keymap.matching("  ", Locale::English).len(),
            ACTIONS.len(),
            "an empty query lists every action"
        );
        assert!(
            keymap
                .matching("no such action", Locale::English)
                .is_empty()
        );
    }

    #[test]
    fn a_page_and_a_tab_find_their_catalogue_entries() {
        assert_eq!(
            page_action(Destination::Settings).map(|spec| spec.id),
            Some("nav.settings")
        );
        assert_eq!(page_action(Destination::Transfers), None);
        assert_eq!(tab_jump_action(9).map(|spec| spec.id), Some("tab.select.9"));
        assert_eq!(tab_jump_action(10), None);
    }

    #[test]
    fn focus_mode_shortcut_is_bound_without_conflicts() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.keystroke("view.focus"),
                Some("alt-shift-f"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.first_conflict(),
                None,
                "view.focus must not collide with any existing action on {platform:?}"
            );
        }
        assert_eq!(
            keystroke_label("alt-shift-f", Platform::Windows),
            "Alt+Shift+F"
        );
        assert_eq!(
            keystroke_label("alt-shift-f", Platform::Linux),
            "Alt+Shift+F"
        );
        assert_eq!(
            keystroke_label("alt-shift-f", Platform::MacOs),
            "\u{2325}\u{21e7}F"
        );
    }

    #[test]
    fn the_tab_strip_is_reached_by_a_chord_that_leaves_tab_and_the_shell_keys_alone() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            let chord = keymap.keystroke("tabs.focus_strip");
            assert_eq!(chord, Some("alt-shift-t"), "{platform:?}");
            let chord = chord.unwrap_or_default();
            assert!(is_bindable(chord), "{platform:?}: {chord}");
            assert!(!chord.contains("tab"), "Tab stays with the terminal");
            assert!(!is_shell_navigation_key(chord), "{platform:?}: {chord}");
            assert_eq!(keymap.terminal_conflict_warning("tabs.focus_strip"), None);
            assert_eq!(
                keymap.first_conflict(),
                None,
                "tabs.focus_strip must not collide with any action on {platform:?}"
            );
        }
        let spec = action("tabs.focus_strip").expect("the strip action is in the catalogue");
        assert_eq!(
            spec.context,
            Context::Shell,
            "reachable from inside a terminal"
        );
        // It can be rebound like every other action, and the binding is applied.
        let mut keymap = Keymap::defaults(Platform::Windows);
        assert_eq!(keymap.set("tabs.focus_strip", "ctrl-alt-shift-y"), Ok(()));
        assert_eq!(
            keymap.keystroke("tabs.focus_strip"),
            Some("ctrl-alt-shift-y")
        );
        assert_eq!(
            keymap.bindings().len(),
            Keymap::defaults(Platform::Windows).bindings().len()
        );
    }

    #[test]
    fn the_inline_command_generator_is_cmd_i_on_macos_and_ctrl_i_elsewhere() {
        // R3: a terminal action, rebindable, colliding with nothing.
        let spec = action("terminal.inline_ai").expect("the generator is in the catalogue");
        assert_eq!(spec.context, Context::Terminal);
        for (platform, chord) in [
            (Platform::MacOs, "cmd-i"),
            (Platform::Windows, "ctrl-i"),
            (Platform::Linux, "ctrl-i"),
        ] {
            let mut keymap = Keymap::defaults(platform);
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
            assert_eq!(
                keymap.keystroke("terminal.inline_ai"),
                Some(chord),
                "{platform:?}"
            );
            // Rebound and unbound like any other action.
            let other = if platform == Platform::MacOs {
                "alt-cmd-shift-i"
            } else {
                "ctrl-alt-shift-i"
            };
            assert_eq!(
                keymap.set("terminal.inline_ai", other),
                Ok(()),
                "{platform:?}"
            );
            assert_eq!(keymap.keystroke("terminal.inline_ai"), Some(other));
            keymap.unbind("terminal.inline_ai");
            assert!(keymap.is_unbound("terminal.inline_ai"));
        }
    }

    #[test]
    fn the_terminal_menu_and_block_actions_are_in_the_catalogue_without_conflicts() {
        // ADR-4: the four terminal actions of the keyboard path, each reachable
        // through the bindings in force and none of them colliding with the rest.
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.first_conflict(),
                None,
                "the defaults collide on {platform:?}"
            );
            for id in [
                "terminal.jump_bottom",
                "terminal.context_menu",
                "terminal.tools_menu",
                "terminal.focus_blocks",
                "terminal.font_increase",
                "terminal.font_decrease",
                "terminal.font_reset",
            ] {
                let spec = action(id).unwrap_or_else(|| panic!("{id} is in the catalogue"));
                assert_eq!(spec.context, Context::Terminal, "{id}");
                assert!(
                    !keymap.keystrokes(id).is_empty(),
                    "{id} has a default on {platform:?}"
                );
            }
        }
        // Every catalogue entry, the new ones included, builds a GPUI binding: the
        // unreachable arm of binding_for is proof enough, but the count says no entry
        // silently dropped its keystrokes.
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            let expected: usize = ACTIONS
                .iter()
                .map(|spec| spec.default_keystrokes(platform).len())
                .sum();
            assert_eq!(keymap.bindings().len(), expected, "{platform:?}");
        }
        for platform in [Platform::Windows, Platform::Linux] {
            let keymap = Keymap::defaults(platform);
            assert_eq!(
                keymap.keystroke("terminal.jump_bottom"),
                Some("ctrl-shift-end"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.context_menu"),
                Some("ctrl-shift-m"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.tools_menu"),
                Some("ctrl-shift-."),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.focus_blocks"),
                Some("ctrl-shift-b"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.font_increase"),
                Some("ctrl-="),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.font_decrease"),
                Some("ctrl--"),
                "{platform:?}"
            );
            assert_eq!(
                keymap.keystroke("terminal.font_reset"),
                Some("ctrl-0"),
                "{platform:?}"
            );
        }
        let macos = Keymap::defaults(Platform::MacOs);
        assert_eq!(macos.keystroke("terminal.jump_bottom"), Some("cmd-down"));
        assert_eq!(
            macos.keystroke("terminal.context_menu"),
            Some("cmd-shift-m")
        );
    }

    #[test]
    fn a_saved_binding_that_collides_only_with_a_new_default_keeps_the_users_changes() {
        // The user bound copy to Ctrl+Shift+M before the catalogue grew the context
        // menu action. The new action's default steps aside; the user's choice and
        // every other saved change survive (R5).
        let saved = KeymapPreferences {
            windows: vec![
                KeymapEntry::new("terminal.copy", "terminal", Some("ctrl-shift-m".to_owned())),
                KeymapEntry::new("palette.open", "shell", Some("ctrl-alt-p".to_owned())),
            ],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(problem, None, "the set is applied, not thrown away");
        assert_eq!(keymap.keystroke("terminal.copy"), Some("ctrl-shift-m"));
        assert_eq!(keymap.keystroke("palette.open"), Some("ctrl-alt-p"));
        assert!(
            keymap.is_unbound("terminal.context_menu"),
            "the new action's default steps aside for the saved binding"
        );
        assert_eq!(keymap.first_conflict(), None);
        assert_eq!(
            keymap.keystroke("terminal.search"),
            Keymap::defaults(Platform::Windows).keystroke("terminal.search"),
            "actions nobody touched keep their defaults"
        );
    }

    #[test]
    fn two_saved_bindings_that_collide_still_fall_back_together() {
        let saved = KeymapPreferences {
            windows: vec![
                KeymapEntry::new("terminal.copy", "terminal", Some("ctrl-shift-m".to_owned())),
                KeymapEntry::new(
                    "terminal.context_menu",
                    "terminal",
                    Some("ctrl-shift-m".to_owned()),
                ),
            ],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(keymap, Keymap::defaults(Platform::Windows));
        assert!(matches!(problem, Some(Problem::Conflict { .. })));
    }

    #[test]
    fn t5_alt_arrows_are_released_to_shell_and_pane_focus_uses_modifier_alt() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            for released in ["alt-left", "alt-right", "alt-up", "alt-down"] {
                let bound = ACTIONS
                    .iter()
                    .find(|spec| keymap.keystrokes(spec.id).iter().any(|k| k == released));
                assert!(
                    bound.is_none(),
                    "{released} must stay free for shell word navigation on {platform:?}, bound to {:?}",
                    bound.map(|s| s.id)
                );
            }
            let expected_prefix = match platform {
                Platform::MacOs => "alt-cmd",
                Platform::Windows | Platform::Linux => "ctrl-alt",
            };
            for dir in ["left", "right", "up", "down"] {
                assert_eq!(
                    keymap.keystroke(&format!("pane.focus-{dir}")),
                    Some(format!("{expected_prefix}-{dir}").as_str()),
                    "{platform:?} pane.focus-{dir}"
                );
                assert_eq!(
                    keymap.keystroke(&format!("pane.move-{dir}")),
                    Some(format!("{expected_prefix}-shift-{dir}").as_str()),
                    "{platform:?} pane.move-{dir}"
                );
            }
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
        }
    }

    #[test]
    fn t5_terminal_zoom_ui_zoom_tabs_nav_and_overview_defaults() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            let m = platform.keystroke_modifier();
            assert_eq!(
                keymap.keystroke("terminal.font_increase"),
                Some(format!("{m}-=").as_str())
            );
            assert_eq!(
                keymap.keystroke("terminal.font_decrease"),
                Some(format!("{m}--").as_str())
            );
            assert_eq!(
                keymap.keystroke("terminal.font_reset"),
                Some(format!("{m}-0").as_str())
            );
            assert_eq!(
                keymap.keystroke("text.size"),
                Some(format!("{m}-shift-=").as_str())
            );
            assert_eq!(
                keymap.keystroke("nav.hosts"),
                Some(format!("{m}-shift-1").as_str())
            );
            assert_eq!(
                keymap.keystroke("nav.local"),
                Some(format!("{m}-shift-2").as_str())
            );
            assert_eq!(
                keymap.keystroke("nav.settings"),
                Some(format!("{m}-shift-3").as_str())
            );
            assert_eq!(
                keymap.keystroke("tabs.overview"),
                Some(format!("{m}-shift-a").as_str())
            );
            for digit in 1..=9 {
                assert_eq!(
                    keymap.keystroke(&format!("tab.select.{digit}")),
                    Some(format!("{m}-{digit}").as_str())
                );
            }
            assert!(
                keymap
                    .keystrokes("tab.next")
                    .iter()
                    .any(|k| k == "ctrl-tab"),
                "ctrl-tab switches to next tab on {platform:?}"
            );
            assert!(
                keymap
                    .keystrokes("tab.previous")
                    .iter()
                    .any(|k| k == "ctrl-shift-tab"),
                "ctrl-shift-tab switches to previous tab on {platform:?}"
            );
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
        }
        // macOS never binds Cmd+Tab (OS app switcher) to any action.
        let mac = Keymap::defaults(Platform::MacOs);
        assert!(
            ACTIONS
                .iter()
                .all(|spec| !mac.keystrokes(spec.id).iter().any(|k| k == "cmd-tab")),
            "macOS must never dead-bind cmd-tab"
        );
    }

    #[test]
    fn t5_resilient_per_entry_resolution_preserves_valid_user_overrides() {
        // Mix of valid user overrides + stale unknown action + context mismatch + invalid key
        // + a user override colliding with a new default (`ctrl-=`): every valid override survives.
        let saved = KeymapPreferences {
            windows: vec![
                KeymapEntry::new("palette.open", "shell", Some("ctrl-alt-p".to_owned())),
                KeymapEntry::new("pane.focus-left", "shell", Some("alt-left".to_owned())),
                KeymapEntry::new("terminal.copy", "terminal", Some("ctrl-=".to_owned())),
                KeymapEntry::new("future.removed", "shell", Some("ctrl-alt-z".to_owned())),
                KeymapEntry::new("language.toggle", "shell", Some("ctrl-alt-l".to_owned())),
                KeymapEntry::new("tab.close", "shell", Some("not-a-key".to_owned())),
            ],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&saved));
        assert_eq!(
            problem,
            Some(Problem::UnknownAction("future.removed".to_owned())),
            "first malformed entry is still reported"
        );
        assert_eq!(
            keymap.keystroke("palette.open"),
            Some("ctrl-alt-p"),
            "valid override survives alongside stale/invalid entries"
        );
        assert_eq!(
            keymap.keystroke("pane.focus-left"),
            Some("alt-left"),
            "explicit user override for old pane.focus-left is preserved"
        );
        assert_eq!(
            keymap.keystroke("terminal.copy"),
            Some("ctrl-="),
            "user override wins over new terminal.font_increase default"
        );
        assert!(
            keymap.is_unbound("terminal.font_increase"),
            "conflicting new default steps aside for the user override"
        );
        assert_eq!(
            keymap.keystroke("tab.close"),
            Keymap::defaults(Platform::Windows).keystroke("tab.close"),
            "invalid entry falls back to its own default without harming other entries"
        );
        assert_eq!(keymap.first_conflict(), None);

        // Colliding pair of user overrides drops only the colliding pair while keeping unrelated valid ones.
        let partial_conflict = KeymapPreferences {
            windows: vec![
                KeymapEntry::new("palette.open", "shell", Some("ctrl-alt-p".to_owned())),
                KeymapEntry::new("nav.hosts", "shell", Some("ctrl-alt-x".to_owned())),
                KeymapEntry::new("nav.settings", "shell", Some("ctrl-alt-x".to_owned())),
            ],
            macos: Vec::new(),
            linux: Vec::new(),
        };
        let (keymap, problem) = Keymap::resolve(Platform::Windows, Some(&partial_conflict));
        assert!(matches!(problem, Some(Problem::Conflict { .. })));
        assert_eq!(keymap.keystroke("palette.open"), Some("ctrl-alt-p"));
        assert_eq!(
            keymap.keystroke("nav.hosts"),
            Keymap::defaults(Platform::Windows).keystroke("nav.hosts")
        );
        assert_eq!(keymap.first_conflict(), None);
    }

    #[test]
    fn t5_manual_rebind_to_alt_arrow_succeeds_and_reports_shell_conflict_warning() {
        for platform in PLATFORMS {
            let mut keymap = Keymap::defaults(platform);
            assert_eq!(keymap.terminal_conflict_warning("pane.focus-left"), None);

            // Rebinding a Shell-context action back to Alt+Left succeeds (user override wins)
            // and surfaces a non-blocking terminal conflict warning.
            keymap
                .set("pane.focus-left", "alt-left")
                .expect("manual Alt+Left override is permitted");
            assert_eq!(keymap.keystroke("pane.focus-left"), Some("alt-left"));
            assert_eq!(
                keymap.terminal_conflict_warning("pane.focus-left"),
                Some("alt-left"),
                "Shell action bound to Alt+Arrow warns about terminal navigation conflict on {platform:?}"
            );

            // OutsideTerminal actions never intercept terminal input, so no warning.
            keymap
                .set("language.toggle", "alt-right")
                .expect("OutsideTerminal Alt+Right is permitted");
            assert_eq!(
                keymap.terminal_conflict_warning("language.toggle"),
                None,
                "OutsideTerminal binding cannot conflict with terminal shell navigation"
            );

            // Resetting removes the warning.
            keymap.reset("pane.focus-left").expect("default available");
            assert_eq!(keymap.terminal_conflict_warning("pane.focus-left"), None);
        }
    }

    #[test]
    fn t5_workspace_nav_and_note_preview_shortcuts_do_not_collide_with_palette() {
        for platform in PLATFORMS {
            let keymap = Keymap::defaults(platform);
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
            let m = platform.keystroke_modifier();
            assert_eq!(
                keymap.keystroke("palette.open"),
                Some(format!("{m}-shift-p").as_str()),
                "Command Palette keeps Mod+Shift+P on {platform:?}"
            );
            assert_eq!(
                keymap.keystroke("notes.toggle_preview"),
                Some(format!("{m}-shift-e").as_str()),
                "Note preview toggle moves to Mod+Shift+E on {platform:?}"
            );
            assert_eq!(page_action(Destination::Ai).map(|s| s.id), Some("nav.ai"));
            assert_eq!(
                page_action(Destination::Notes).map(|s| s.id),
                Some("nav.notes")
            );
            assert!(keymap.keystroke("nav.ai").is_some());
            assert!(keymap.keystroke("nav.notes").is_some());
        }
    }

    #[test]
    fn command_history_shortcut_is_bound_across_platforms_without_conflicts() {
        let spec = action("history.open").expect("history.open is in the catalogue");
        assert_eq!(spec.context, Context::Shell);
        for (platform, expected) in [
            (Platform::MacOs, "cmd-shift-h"),
            (Platform::Windows, "ctrl-shift-h"),
            (Platform::Linux, "ctrl-shift-h"),
        ] {
            let mut keymap = Keymap::defaults(platform);
            assert_eq!(keymap.first_conflict(), None, "{platform:?}");
            assert_eq!(
                keymap.keystroke("history.open"),
                Some(expected),
                "{platform:?}"
            );
            let rebound = if platform == Platform::MacOs {
                "alt-cmd-shift-h"
            } else {
                "ctrl-alt-shift-h"
            };
            assert_eq!(keymap.set("history.open", rebound), Ok(()));
            assert_eq!(keymap.keystroke("history.open"), Some(rebound));
            keymap.unbind("history.open");
            assert!(keymap.is_unbound("history.open"));
        }
    }
}
