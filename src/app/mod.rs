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
/// The RDP and VNC surfaces a desktop session draws (R18-R20, R23).
pub mod desktop;
/// The clipboard a remote desktop shares with this computer (R1-R4).
pub mod desktop_clipboard;
/// The system's file and folder chooser, behind a seam a test can answer (R8).
pub mod file_prompt;
/// Process-level multi-window coordinator (`AppHub`) and window geometry clamping (R5, R12).
pub mod hub;
pub mod icons;
pub mod keymap;
/// Shared Markdown renderer for AI replies and runbook notes (ADR-1).
pub mod markdown;
/// Local MCP Server controller and GPUI backend bridge (R1, R7, R8, R10, R11).
pub mod mcp;
/// External MCP Client manager and device-local server registry (R7, R11).
pub mod mcp_client;
/// On-demand SSH remote monitoring state (R1, R2).
pub mod monitor;
/// Runbook notes library and panel state (R2, R3, R4).
pub mod notes;
pub mod palette;
/// The step from a decoded image preview to an image GPUI draws (R4).
pub mod render_image;
/// The serial sessions a saved device opens, and the port list behind them (R17, R21).
pub mod scrollbar;
pub mod serial;
pub mod snippets;
pub mod terminal;
pub mod text_area;
pub mod text_field;
pub mod theme;
mod view;
/// IDE-style unified workbench layout state (R2, R3).
pub mod workbench;
pub mod workspace;

#[cfg(test)]
mod tests;

pub use hub::{AppHub, MIN_WINDOW_SIZE, gpui_window_bounds_to_saved};
pub use keymap::TERMINAL_KEY_CONTEXT;
// The logic that draws nothing has a crate of its own; its modules keep their paths here.
pub use shellune_app_model::{
    automation, copy, files, forwarding, glyphs, hosts, inband, layout, monogram, nav, notify,
    os_icons, path_open, product, proxy_bridge, remote, shells, telnet, transfers, update,
};
pub use view::ShelluneView;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Application, KeyBinding, TitlebarOptions, WindowBounds, WindowHandle,
    WindowId, WindowOptions, px, size,
};
use shellune_core::SavedWindowBounds;
use shellune_storage::{HostStore, PreferencesStore, SecretStore, TrustStore, WorkspaceStore};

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
            NewWindow,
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
            ToggleBottomDrawer,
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
/// [`Keymap::resolve`]. The keys a page answers itself ([`keymap::page_bindings`])
/// come along.
#[must_use]
pub fn key_bindings(platform: Platform) -> Vec<KeyBinding> {
    let mut bindings = Keymap::defaults(platform).bindings();
    bindings.extend(keymap::page_bindings(platform));
    bindings
}

/// Replaces every binding of the application with the ones a map holds.
///
/// GPUI has no per-binding removal, so the whole key map is rebuilt: unbound actions
/// then really are unbound and their combinations fall through to the terminal
/// program, which is what "hand the key back" means.
pub fn apply_keymap(cx: &mut App, keymap: &Keymap) {
    cx.clear_key_bindings();
    cx.bind_keys(keymap.bindings());
    // The pages' own keys are not the user's to rebind and stay through every change.
    cx.bind_keys(keymap::page_bindings(keymap.platform()));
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

/// What tapping the application icon has to do (R5, R13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReopenChoice {
    /// A window this application still owns is alive: bring it back, do not build one.
    Activate(WindowId),
    /// No window survived the close: only now does the creation path run.
    OpenMain,
}

/// Multi-window reopen decision (R5): prefers `last_active` when still alive, otherwise
/// falls back to the first surviving registered window, and opens a fresh window only
/// when none survive.
#[must_use]
pub fn reopen_choice_multi(
    last_active: Option<WindowId>,
    registered: &[WindowId],
    open: &[WindowId],
) -> ReopenChoice {
    if let Some(id) = last_active
        && open.contains(&id)
    {
        return ReopenChoice::Activate(id);
    }
    if let Some(id) = registered.iter().copied().find(|id| open.contains(id)) {
        return ReopenChoice::Activate(id);
    }
    ReopenChoice::OpenMain
}

/// Starts the Shellune application and restores saved windows (or opens the initial window).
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
    // the transfer/forward confirmation question has to be asked across every open window
    // here or not at all (R5, R9).
    application.on_should_terminate(allow_termination);
    application.run(|cx: &mut App| {
        AppHub::ensure(cx);
        cx.bind_keys(key_bindings(Platform::current()));
        if let Err(error) = open_startup_windows(cx) {
            eprintln!("shellune: failed to open the main window: {error}");
        }
        cx.activate(true);
    });
}

/// Answers a request to terminate the application across all open windows: `true` lets it
/// end (R5, R9).
///
/// Iterates every surviving window registered in [`AppHub`] (prioritizing the last active
/// window first). If any window has active transfers, active forwards, or held writes,
/// that window is revealed and refuses termination until the user confirms.
pub fn allow_termination(cx: &mut App) -> bool {
    let handles = AppHub::all_surviving_handles(cx);
    if handles.is_empty() {
        return true;
    }
    for handle in handles {
        let allowed = handle
            .update(cx, |view, window, cx| {
                view.on_app_should_terminate(window, cx)
            })
            .unwrap_or(true);
        if !allowed {
            return false;
        }
    }
    true
}

/// Brings the last active (or first surviving) window back after the application icon is
/// clicked, or opens a fresh window if none survive (R5, R13).
pub fn reopen_main_window(cx: &mut App) -> Result<(), String> {
    let open: Vec<WindowId> = cx
        .windows()
        .into_iter()
        .map(|handle| handle.window_id())
        .collect();
    let last_active = AppHub::last_active(cx);
    let registered = AppHub::registered_ids(cx);
    match reopen_choice_multi(last_active, &registered, &open) {
        ReopenChoice::Activate(target_id) => {
            let Some(handle) = AppHub::handle_of(target_id, cx) else {
                return open_startup_windows(cx);
            };
            match handle.update(cx, |view, window, cx| view.reveal_after_reopen(window, cx)) {
                Ok(()) => {
                    cx.activate(true);
                    Ok(())
                }
                Err(_) => open_startup_windows(cx),
            }
        }
        ReopenChoice::OpenMain => open_startup_windows(cx),
    }
}

/// The `0xRRGGBB` floor a window opens on for a linked shell+terminal [`theme::UiThemePreset`]
/// and [`theme::ThemeChoice`] under the system's `appearance` (R1, R7).
fn initial_floor_with_preset(
    choice: theme::ThemeChoice,
    preset: theme::UiThemePreset,
    appearance: gpui::WindowAppearance,
) -> u32 {
    let system_dark = matches!(
        appearance,
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    );
    let effective = preset.effective_appearance(choice, system_dark);
    preset.canvas_color(effective)
}

/// Builds standard [`WindowOptions`] enforcing [`MIN_WINDOW_SIZE`] (`720x480`) and
/// display-clamped `window_bounds` (R5).
pub(crate) fn shellune_window_options(bounds: WindowBounds, cx: &App) -> WindowOptions {
    // The window is filled with the floor its first frame paints, in the palette the
    // saved theme gives, before that frame exists: a light window no longer opens on
    // a black flash (R7). The platform applies it where it can (Windows).
    gpui::set_initial_window_background(gpui::rgb(initial_floor_with_preset(
        view::saved_theme_choice(),
        view::saved_ui_theme_preset(),
        cx.window_appearance(),
    )));
    WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(MIN_WINDOW_SIZE.0), px(MIN_WINDOW_SIZE.1))),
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
    }
}

/// Opens the initial window(s) on startup, restoring persisted multi-window bounds and
/// layouts from `workspace.json` v2 (losslessly supporting v1 single-window snapshots).
fn open_startup_windows(cx: &mut App) -> Result<(), String> {
    AppHub::ensure(cx);
    let data_root = view::default_data_root();
    let restore_choice = PreferencesStore::at(&data_root)
        .load()
        .restore_windows()
        .to_owned();
    let saved_windows: Vec<Option<SavedWindowBounds>> = if restore_choice == "discard" {
        vec![None]
    } else {
        WorkspaceStore::at(&data_root)
            .load()
            .ok()
            .map(|snapshot| {
                if snapshot.windows().is_empty() {
                    vec![None]
                } else {
                    snapshot.windows().iter().map(|w| w.bounds()).collect()
                }
            })
            .unwrap_or_else(|| vec![None])
    };

    let first_bounds = hub::initial_window_bounds(saved_windows[0], 0, cx);
    let first_options = shellune_window_options(first_bounds, cx);
    let first_handle = cx
        .open_window(first_options, |window, cx| {
            let view = cx.new(ShelluneView::launching);
            window.focus(view.read(cx).root_focus());
            view
        })
        .map_err(|error| format!("{error:#}"))?;
    let first_saved = gpui_window_bounds_to_saved(first_bounds);
    let first_slot = AppHub::register_window(first_handle, data_root.clone(), first_saved, cx);
    let _ = first_handle.update(cx, |view, window, cx| {
        view.attach_window_registration(first_handle.window_id(), first_slot, window, cx);
    });

    // Restore additional windows (window index 1..N) with their clamped bounds and layouts.
    // With Ask, the first window asks once and opens the rest after the answer (R7).
    for (idx, saved) in saved_windows
        .into_iter()
        .enumerate()
        .skip(if restore_choice == "ask" {
            usize::MAX
        } else {
            1
        })
    {
        let bounds = hub::initial_window_bounds(saved, idx, cx);
        let options = shellune_window_options(bounds, cx);
        let root_clone = data_root.clone();
        let handle = cx
            .open_window(options, move |window, cx| {
                let view = cx.new(|cx| {
                    ShelluneView::for_restored_window(
                        cx,
                        HostStore::at(root_clone.clone()),
                        TrustStore::at(root_clone),
                        idx,
                    )
                });
                window.focus(view.read(cx).root_focus());
                view
            })
            .map_err(|error| format!("{error:#}"))?;
        let slot = AppHub::register_window(
            handle,
            data_root.clone(),
            gpui_window_bounds_to_saved(bounds),
            cx,
        );
        let _ = handle.update(cx, |view, window, cx| {
            view.attach_window_registration(handle.window_id(), slot, window, cx);
        });
    }
    Ok(())
}

/// Opens the saved workspaces after window index 0 when the startup Ask prompt was
/// answered with Restore (R7).
pub(crate) fn open_restored_additional_windows(
    snapshot: &shellune_core::WorkspaceSnapshot,
    data_root: &std::path::Path,
    cx: &mut App,
) {
    AppHub::ensure(cx);
    if snapshot.windows().len() <= 1 {
        return;
    }
    let data_root = data_root.to_path_buf();
    for (idx, saved_window) in snapshot.windows().iter().enumerate().skip(1) {
        let bounds = hub::initial_window_bounds(saved_window.bounds(), idx, cx);
        let options = shellune_window_options(bounds, cx);
        let root_clone = data_root.clone();
        let saved_snapshot = snapshot.clone();
        let Ok(handle) = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                ShelluneView::for_restored_window_from_snapshot(
                    cx,
                    HostStore::at(root_clone.clone()),
                    TrustStore::at(root_clone),
                    idx,
                    saved_snapshot.clone(),
                )
            });
            window.focus(view.read(cx).root_focus());
            view
        }) else {
            continue;
        };
        let slot = AppHub::register_window(
            handle,
            data_root.clone(),
            gpui_window_bounds_to_saved(bounds),
            cx,
        );
        let _ = handle.update(cx, |view, window, cx| {
            view.attach_window_registration(handle.window_id(), slot, window, cx);
        });
    }
}

/// Opens an additional Shellune window sharing `data_root`, Vault, stores, preferences,
/// and singleton MCP server with existing windows (R5).
pub fn open_additional_window(
    cx: &mut App,
    data_root: PathBuf,
    secrets: Option<Arc<dyn SecretStore>>,
    saved_bounds: Option<SavedWindowBounds>,
    online: bool,
) -> Result<WindowHandle<ShelluneView>, String> {
    AppHub::ensure(cx);
    let existing = AppHub::window_count_for_root(&data_root, cx);
    let bounds = hub::initial_window_bounds(saved_bounds, existing, cx);
    let options = shellune_window_options(bounds, cx);
    let shared_secrets = secrets
        .or_else(|| AppHub::shared_secrets(&data_root, cx))
        .unwrap_or_else(view::default_secret_store);
    AppHub::register_secrets(&data_root, Arc::clone(&shared_secrets), cx);

    let root_for_view = data_root.clone();
    let handle = cx
        .open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                ShelluneView::for_additional_window(
                    cx,
                    HostStore::at(root_for_view.clone()),
                    TrustStore::at(root_for_view),
                    shared_secrets,
                    online,
                )
            });
            window.focus(view.read(cx).root_focus());
            view
        })
        .map_err(|error| format!("{error:#}"))?;
    let slot = AppHub::register_window(handle, data_root, gpui_window_bounds_to_saved(bounds), cx);
    let _ = handle.update(cx, |view, window, cx| {
        view.attach_window_registration(handle.window_id(), slot, window, cx);
    });
    Ok(handle)
}
