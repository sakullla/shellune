//! GPUI application shell: product identity, window startup, key bindings and the
//! root view.
//!
//! Everything render-independent (hosts, sessions, transfers, safe errors) lives in
//! `shellune-core`; this module composes it into GPUI state. The pieces are split
//! so that the visual system can change without touching domain logic:
//!
//! * [`product`] — name, pronunciation and the two taglines fixed by R18;
//! * [`copy`] — every rendered string, in English and Chinese;
//! * [`theme`] — palette, spacing, type scale, zoom and contrast arithmetic;
//! * [`nav`] — the destinations and their platform shortcuts;
//! * [`keymap`] — the action catalogue and the bindings in force (R5);
//! * [`workspace`] — the shell state and its honest section statuses;
//! * [`snippets`] — the saved shortcut commands and the manager's own state (R6);
//! * [`components`] — reusable view pieces;
//! * [`update`] — where an update is and what each failure is called (R2, R3);
//! * [`view`] — the composition the user actually sees.

/// Built-in AI assistant state: provider library, local history, and explicit context (R5, R6).
pub mod ai;
/// The batch task panel: its model, its preview and its run (R19, R21).
pub mod batch;
#[cfg(feature = "ui-capture")]
pub mod capture;
#[cfg(any(test, feature = "ui-capture"))]
pub mod catalog;
pub mod components;
pub mod copy;
/// The RDP and VNC surfaces a desktop session draws (R18-R20, R23).
pub mod desktop;
/// The clipboard a remote desktop shares with this computer (R1-R4).
pub mod desktop_clipboard;
pub mod files;
pub mod forwarding;
pub mod glyphs;
pub mod hosts;
pub mod icons;
pub mod keymap;
pub mod layout;
/// Shared Markdown renderer for AI replies and runbook notes (ADR-1).
pub mod markdown;
/// Local MCP Server controller and GPUI backend bridge (R1, R7, R8, R10, R11).
pub mod mcp;
pub mod monogram;
pub mod nav;
/// Runbook notes library and panel state (R2, R3, R4).
pub mod notes;
/// Desktop notifications for terminals in the background (R2).
pub mod notify;
pub mod os_icons;
pub mod palette;
pub mod product;
pub mod remote;
/// The serial sessions a saved device opens, and the port list behind them (R17, R21).
pub mod scrollbar;
pub mod serial;
pub mod snippets;
pub mod terminal;
pub mod text_area;
pub mod text_field;
pub mod theme;
pub mod transfers;
/// Self-update: the stages of an update, its failures in words, and the seam the window
/// calls the updater through (R2, R3).
pub mod update;
mod view;
#[cfg(test)]
pub use view::custom_titlebar as titlebar_for_test;
pub mod workspace;

#[cfg(test)]
mod tests;

pub use keymap::TERMINAL_KEY_CONTEXT;
pub use view::ShelluneView;

use gpui::{
    App, AppContext, Application, Bounds, Global, KeyBinding, TitlebarOptions, WindowBounds,
    WindowHandle, WindowId, WindowOptions, px, size,
};

use crate::app::keymap::Keymap;
use crate::app::nav::Platform;

/// Keyboard actions the shell understands.
///
/// They are actions rather than raw key handlers so that the same intent can be
/// triggered by a shortcut, a menu item or a test without duplicating the logic.
pub mod actions {
    gpui::actions!(
        shellune,
        [
            GoToLocalShells,
            GoToHosts,
            GoToSessions,
            GoToTransfers,
            GoToForwards,
            GoToSettings,
            NextDestination,
            PreviousDestination,
            CycleTextSize,
            ToggleLanguage,
            DismissNotice,
            NewLocalShell,
            OpenPalette,
            CloseActiveTab,
            ReconnectSession,
            NextTab,
            PreviousTab,
            SelectTab1,
            SelectTab2,
            SelectTab3,
            SelectTab4,
            SelectTab5,
            SelectTab6,
            SelectTab7,
            SelectTab8,
            SelectTab9,
            ToggleSidebar,
            SplitPaneRight,
            SplitPaneDown,
            ZoomPane,
            FocusPaneLeft,
            FocusPaneRight,
            FocusPaneUp,
            FocusPaneDown,
            ResizePaneLeft,
            ResizePaneRight,
            ResizePaneUp,
            ResizePaneDown,
            MovePaneLeft,
            MovePaneRight,
            MovePaneUp,
            MovePaneDown,
            MoveTabLeft,
            MoveTabRight,
            FilesUpload,
            FilesDownload,
            TerminalSearch,
            TerminalCopy,
            TerminalPaste,
            ShowCopied
        ]
    );
}

/// Shortcuts for one platform, as a fresh set of defaults.
///
/// The catalogue in [`keymap`] is the only place a shortcut is written down; this
/// function just asks it for the defaults, which is what a first start and a damaged
/// preferences file both bind. A user's changes come from [`Keymap::bindings`] after
/// [`Keymap::resolve`].
#[must_use]
pub fn key_bindings(platform: Platform) -> Vec<KeyBinding> {
    Keymap::defaults(platform).bindings()
}

/// Replaces every binding of the application with the ones a map holds.
///
/// GPUI has no per-binding removal, so the whole key map is rebuilt: unbound actions
/// then really are unbound and their combinations fall through to the terminal
/// program, which is what "hand the key back" means.
pub fn apply_keymap(cx: &mut App, keymap: &Keymap) {
    cx.clear_key_bindings();
    cx.bind_keys(keymap.bindings());
}

/// Number of tabs that have a jump shortcut.
pub const TAB_JUMP_COUNT: usize = 9;

/// Time a connection may take before its progress card appears.
pub const CONNECT_STATE_FLOOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// One attempt owns its deadline and a single redraw while its progress is visible.
#[derive(Debug)]
pub struct ConnectionWait {
    since: std::time::Instant,
    wake: std::cell::OnceCell<gpui::Task<()>>,
    expired: std::rc::Rc<std::cell::Cell<bool>>,
}

impl ConnectionWait {
    fn new() -> Self {
        Self {
            since: std::time::Instant::now(),
            wake: Default::default(),
            expired: Default::default(),
        }
    }

    fn elapsed(&self) -> std::time::Duration {
        self.since.elapsed()
    }

    fn visible(&self) -> bool {
        self.expired.get() || self.elapsed() >= CONNECT_STATE_FLOOR
    }

    fn due<T: 'static>(&self, cx: &mut gpui::Context<T>) -> bool {
        let remaining = CONNECT_STATE_FLOOR.saturating_sub(self.elapsed());
        if self.expired.get() || remaining.is_zero() {
            return true;
        }
        self.wake.get_or_init(|| {
            let expired = self.expired.clone();
            let timer = cx.background_executor().timer(remaining);
            cx.spawn(async move |this, cx| {
                timer.await;
                expired.set(true);
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        false
    }
}

/// Default window size the layout is designed for.
pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1120.0, 720.0);

/// The main window, for as long as the application keeps it (R13).
///
/// macOS hides the window on the red button instead of destroying it, so the handle has
/// to outlive a frame: a Dock click can ask for the window minutes later. Keeping it here
/// rather than in the view is what lets "one window, never two" be decided before any
/// window is built.
struct MainWindow(Option<WindowHandle<ShelluneView>>);

impl Global for MainWindow {}

/// What tapping the application icon has to do (R13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReopenChoice {
    /// A window this application still owns is alive: bring it back, do not build one.
    Activate(WindowId),
    /// No window survived the close: only now does the one creation path run.
    OpenMain,
}

/// Decides between restoring a surviving window and creating the main one (R13).
///
/// `open` is what the application still has. A remembered handle that is no longer in it
/// is stale - that window was really closed - and must not keep a new window from being
/// opened. Any other answer would either leave the user with no window at all or put a
/// second one beside the window that is merely hidden or minimised.
#[must_use]
pub fn reopen_choice(main: Option<WindowId>, open: &[WindowId]) -> ReopenChoice {
    match main {
        Some(id) if open.contains(&id) => ReopenChoice::Activate(id),
        _ => ReopenChoice::OpenMain,
    }
}

/// Starts the Shellune application and opens the main window.
pub fn run() {
    let application = Application::new().with_assets(icons::Assets);
    // A Dock click or a second launch reaches the application, not a window, so the
    // handler is registered before the first window exists: an early click is not lost.
    application.on_reopen(|cx| {
        if let Err(error) = reopen_main_window(cx) {
            eprintln!("shellune: failed to reopen the main window: {error}");
        }
    });
    // Cmd+Q and the Dock's Quit end the application without ever closing a window, so
    // the transfer question has to be asked here or not at all (R9). Only macOS reaches
    // this; elsewhere the hook is never installed and quitting is unchanged.
    application.on_should_terminate(allow_termination);
    application.run(|cx: &mut App| {
        cx.bind_keys(key_bindings(Platform::current()));
        if let Err(error) = open_main_window(cx) {
            eprintln!("shellune: failed to open the main window: {error}");
        }
        cx.activate(true);
    });
}

/// Answers a request to terminate the application: `true` lets it end (R9).
///
/// The question belongs to the main window, because it is drawn there and lists the
/// work that would stop. A termination that arrives with no window - the last one was
/// really closed - has nothing to ask about and is allowed. A window that is already
/// confirmed, or has nothing running, answers `true` too, so an ordinary quit stays as
/// quick as it always was.
pub fn allow_termination(cx: &mut App) -> bool {
    let Some(handle) = cx.try_global::<MainWindow>().and_then(|main| main.0) else {
        return true;
    };
    handle
        .update(cx, |view, window, cx| {
            view.on_app_should_terminate(window, cx)
        })
        // A window that went away between the request and the question cannot be asked,
        // and there is nothing left to protect.
        .unwrap_or(true)
}

/// Brings the main window back after the application icon is clicked (R13).
///
/// A window that survived the close - hidden on macOS, or minimised - is activated. Its
/// view, terminals, transfers and forwards were never dropped, so nothing reconnects and
/// no tab is duplicated. Only when no window survives does the shared entry create one,
/// which is also the path a first launch takes.
pub fn reopen_main_window(cx: &mut App) -> Result<(), String> {
    let open: Vec<WindowId> = cx
        .windows()
        .into_iter()
        .map(|handle| handle.window_id())
        .collect();
    let main = cx.try_global::<MainWindow>().and_then(|main| main.0);
    match reopen_choice(main.map(|handle| handle.window_id()), &open) {
        ReopenChoice::Activate(_) => {
            // The choice only names a window that is in `open`, and every window this
            // application owns came from `open_main_window`, so the handle is here.
            let Some(handle) = main else {
                return Err("the main window handle is missing".to_owned());
            };
            match handle.update(cx, |view, window, cx| view.reveal_after_reopen(window, cx)) {
                Ok(()) => {
                    cx.activate(true);
                    Ok(())
                }
                // The window went away between the check and the activation. That is the
                // one case where a reopen still has to create one after all.
                Err(_) => {
                    cx.set_global(MainWindow(None));
                    open_main_window(cx)
                }
            }
        }
        ReopenChoice::OpenMain => {
            // A stale handle is dropped before the new window exists: keeping it would
            // make the next reopen look at a window that is gone.
            cx.set_global(MainWindow(None));
            open_main_window(cx)
        }
    }
}

/// The `0xRRGGBB` floor a window opens on: the canvas of the palette `choice` gives
/// under the system's `appearance` (R7).
fn initial_floor(choice: theme::ThemeChoice, appearance: gpui::WindowAppearance) -> u32 {
    let system_dark = matches!(
        appearance,
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    );
    theme::palette::CANVAS.value(choice.appearance(system_dark))
}

fn open_main_window(cx: &mut App) -> Result<(), String> {
    let (width, height) = DEFAULT_WINDOW_SIZE;
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    // The window is filled with the floor its first frame paints, in the palette the
    // saved theme gives, before that frame exists: a light window no longer opens on
    // a black flash (R7). The platform applies it where it can (Windows).
    gpui::set_initial_window_background(gpui::rgb(initial_floor(
        view::saved_theme_choice(),
        cx.window_appearance(),
    )));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // No application floor: a narrow window is the window system's business, and
        // the product is validated at the default size.
        window_min_size: None,
        // Windows and macOS draw no title bar of their own: the top row of the window
        // is the caption (see `view::titlebar`). Linux keeps the system's.
        titlebar: Some(TitlebarOptions {
            title: Some(product::NAME.into()),
            appears_transparent: view::custom_titlebar(Platform::current()),
            // Centred on the top row at the text size the window opens with: the row
            // grows with the text and the system's buttons do not (R2).
            traffic_light_position: (Platform::current() == Platform::MacOs).then(|| {
                let metrics = theme::Metrics::new(view::saved_zoom());
                let (x, y) = view::traffic_light_position(metrics);
                gpui::point(px(x), px(y))
            }),
        }),
        app_id: Some(product::APP_ID.to_string()),
        ..Default::default()
    };

    let handle = cx
        .open_window(options, |window, cx| {
            // The window opens on its start: the brand is the first frame and the
            // stores are read behind it (R7).
            let view = cx.new(ShelluneView::launching);
            // Give the shell the keyboard before the user clicks anything, so the
            // navigation shortcuts work in the first frame.
            window.focus(view.read(cx).root_focus());
            view
        })
        .map_err(|error| format!("{error:#}"))?;
    // Remembered so that a Dock click restores this window instead of building another
    // one, and so a reopen can tell a hidden window from a closed one (R13).
    cx.set_global(MainWindow(Some(handle)));
    Ok(())
}
