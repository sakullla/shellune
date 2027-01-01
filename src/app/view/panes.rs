//! Nested panes, tab placement and the saved layout (R4).
//!
//! A leaf names a session or a target that has not been started. Restoring a
//! snapshot installs pending leaves only: no shell, connection, ProxyCommand or
//! forward is started here. Input is given to the active pane. Closing one leaf
//! leaves the others in place.

mod templates;

use gpui::prelude::*;
use gpui::{
    Context, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, SharedString, Window, div, px,
};
use shellune_core::{
    LocalShell, PaneId, PaneTarget, PanelSection, SessionId, SessionKind, SplitAxis, TabId,
    TerminalMode, WorkspaceSnapshot,
};
use shellune_storage::WorkspaceStore;

use crate::app::components::Variant;
use crate::app::icons::Icon;
use crate::app::layout::{Direction, LayoutNotice, Node};
use crate::app::nav::Destination;
use crate::app::terminal::FOCUS_EXIT_BAR_HEIGHT;
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::view::{LockedTabClose, ShelluneView, SplitDrag};

/// The width of the band between two split panes that the pointer drags, before scaling (R4).
const DIVIDER_BAND: f32 = 6.0;

/// The crisp 1px centre hairline drawn inside the split divider band.
const DIVIDER_LINE: f32 = 1.0;

/// The length of the in-band grip pill on a hovered or focused split divider, before scaling.
const DIVIDER_GRIP_LENGTH: f32 = 24.0;

/// The thickness of the in-band grip pill inside the split divider band.
const DIVIDER_GRIP_THICKNESS: f32 = 3.0;

/// The height of a split pane's own head, before density scaling (R4).
const PANE_HEAD_HEIGHT: f32 = 22.0;

/// The edge of the emblem on a pane still waiting to start, before zoom.
const PENDING_EMBLEM_SIZE: f32 = 40.0;

/// The edge of the split icon in a tab's pane count, in logical pixels before zoom.
const TAB_PANES_ICON: f32 = 10.0;

/// The height of a tab's pane count, in logical pixels before zoom.
const TAB_PANES_HEIGHT: f32 = 16.0;

/// The widest the explanation on a waiting pane grows before it wraps.
const PENDING_WORDS_MAX_WIDTH: f32 = 420.0;

// The height of the top-center hover trigger zone is owned by the terminal overlay
// layout (`terminal::FOCUS_EXIT_BAR_HEIGHT`); this file only draws the control.

impl ShelluneView {
    /// Reads `workspace.json` into pending panes.
    ///
    /// A missing file is a first run and leaves the page the caller selected.
    /// A damaged file is reported and left unchanged. Nothing in the snapshot is
    /// started.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub(super) fn restore_workspace_layout(&mut self) {
        let store = WorkspaceStore::at(self.store.root());
        let read = store.load().map_err(|error| error.to_string());
        self.adopt_workspace_layout(read);
    }

    /// Takes `workspace.json` as it was read: now, or behind the splash (R7). The
    /// hosts are adopted first, so a pane that names a deleted record is marked.
    pub(super) fn adopt_workspace_layout(
        &mut self,
        read: Result<shellune_core::WorkspaceSnapshot, String>,
    ) {
        if self.skip_workspace_restore {
            self.layout_persist = true;
            self.publish_own_workspace_to_hub();
            return;
        }
        if self.restore_windows_action() == "discard" {
            self.layout_persist = true;
            self.publish_own_workspace_to_hub();
            return;
        }
        match read {
            Err(error) => {
                self.layout_persist = false;
                self.layout_error = Some(error);
            }
            Ok(snapshot) => {
                if self.restore_windows_action() == "ask"
                    && snapshot
                        .windows()
                        .iter()
                        .any(|window| !window.tabs().is_empty())
                {
                    self.pending_restore_windows = Some(snapshot);
                    return;
                }
                self.install_restored_workspace_snapshot(&snapshot);
            }
        }
    }

    /// Installs one saved window of `snapshot` as waiting panes (R7).
    fn install_restored_workspace_snapshot(&mut self, snapshot: &WorkspaceSnapshot) {
        self.layout_persist = true;
        // A pane may name a host or a connection of another protocol; both are
        // saved records, so a restore asks the book about either one.
        let restored = snapshot.restore(|id| self.book.contains_connection(id));
        let target_index = self.restore_window_index.unwrap_or(0);
        let Some(window_restored) = restored.windows().get(target_index) else {
            self.publish_own_workspace_to_hub();
            return;
        };
        if let Some(bounds) = window_restored.bounds()
            && self.window_bounds.is_none()
        {
            self.window_bounds = Some(bounds);
        }
        if window_is_blank(window_restored) {
            self.publish_own_workspace_to_hub();
            return;
        }
        let section = window_restored.panel().section();
        let visible = window_restored.panel().visible();
        self.workspace.install_restored_window(window_restored);
        if visible {
            match section {
                PanelSection::Hosts => {
                    self.workspace.select(Destination::Hosts);
                }
                PanelSection::Transfers => {
                    self.workspace.select(Destination::Transfers);
                }
                PanelSection::Forwards => {
                    self.workspace.select(Destination::Forwards);
                    self.workspace.set_context(PanelSection::Forwards);
                }
                PanelSection::Files | PanelSection::None => {}
            }
        }
        if self.workspace.layout().has_tabs() {
            self.session_terminal = true;
            self.active = self.workspace.layout().active_session();
        }
        self.publish_own_workspace_to_hub();
    }

    /// Restores the saved windows after the Ask prompt was accepted (R7).
    pub(super) fn confirm_restore_windows(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.pending_restore_windows.take() else {
            return;
        };
        let materializing = snapshot.windows().len() > 1;
        self.restore_windows_materializing = materializing;
        self.install_restored_workspace_snapshot(&snapshot);
        if materializing {
            let root = self.store.root().to_path_buf();
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                crate::app::open_restored_additional_windows(&snapshot, &root, cx);
                let _ = weak.update(cx, |view, cx| {
                    view.restore_windows_materializing = false;
                    cx.notify();
                });
            });
        }
        cx.notify();
    }

    /// Starts with a blank window instead of restoring when Ask was chosen (R7).
    pub(super) fn discard_restore_windows(&mut self, cx: &mut Context<Self>) {
        if self.pending_restore_windows.take().is_none() {
            return;
        }
        self.restore_windows_materializing = false;
        self.layout_persist = true;
        self.publish_own_workspace_to_hub();
        cx.notify();
    }

    /// Publishes this window's latest layout and bounds into [`AppHub`]'s shared
    /// multi-window workspace table without writing `workspace.json` to disk (R5).
    pub(super) fn publish_own_workspace_to_hub(&self) {
        let Some(wid) = self.window_id else {
            return;
        };
        let Ok(own_window) = self.workspace.capture_window_workspace(self.window_bounds) else {
            return;
        };
        let mut shared = self.hub_workspaces.borrow_mut();
        if let Some((num, _, slot)) = shared.iter_mut().find(|(_, id, _)| *id == wid) {
            *num = self.window_number;
            *slot = own_window;
        } else {
            shared.push((self.window_number, wid, own_window));
        }
        shared.sort_by_key(|(num, _, _)| *num);
    }

    /// Whether this window is allowed to persist `workspace.json`.
    pub(crate) fn layout_persist_enabled(&self) -> bool {
        self.layout_persist
    }

    /// Captures this window's live layout, bounds, and `layout_persist` flag for the
    /// process-wide `on_app_quit` multi-window snapshot freeze (R5).
    pub(crate) fn capture_for_app_quit(&self) -> Option<(shellune_core::WindowWorkspace, bool)> {
        self.workspace
            .capture_window_workspace(self.window_bounds)
            .ok()
            .map(|ws| (ws, self.layout_persist))
    }

    /// Pre-seeds this window's previously persisted [`WindowWorkspace`] into `hub_workspaces`
    /// while the window is still on `Startup::Splash` (`layout_persist == false`), so a sibling
    /// window checkpointing before splash completes never drops this window's saved tabs (R5).
    ///
    /// Does nothing if `workspace.json` is missing/damaged or if an entry is already present.
    pub(super) fn seed_splash_workspace_in_hub(&self) {
        let Some(wid) = self.window_id else {
            return;
        };
        if self
            .hub_workspaces
            .borrow()
            .iter()
            .any(|(_, id, _)| *id == wid)
        {
            return;
        }
        let target_index = self.restore_window_index.unwrap_or(0);
        let Ok(snapshot) = WorkspaceStore::at(self.store.root()).load() else {
            return;
        };
        let Some(saved_window) = snapshot.windows().get(target_index).cloned() else {
            return;
        };
        let mut shared = self.hub_workspaces.borrow_mut();
        if !shared.iter().any(|(_, id, _)| *id == wid) {
            shared.push((self.window_number, wid, saved_window));
            shared.sort_by_key(|(num, _, _)| *num);
        }
    }

    /// Writes the multi-window v2 layout (including per-window device-local bounds)
    /// when a user edit is allowed to (R5).
    ///
    /// Window shutdown turns persistence off first, so closing the last window cannot
    /// replace the saved tree with an empty one. The snapshot has no secrets,
    /// sockets or process handles.
    pub(super) fn checkpoint_layout(&mut self) {
        if !self.layout_persist || self.restore_persistence_blocked() {
            return;
        }
        let Ok(own_window) = self.workspace.capture_window_workspace(self.window_bounds) else {
            return;
        };
        let windows = if let Some(wid) = self.window_id {
            let mut shared = self.hub_workspaces.borrow_mut();
            if let Some((num, _, slot)) = shared.iter_mut().find(|(_, id, _)| *id == wid) {
                *num = self.window_number;
                *slot = own_window;
            } else {
                shared.push((self.window_number, wid, own_window));
            }
            shared.sort_by_key(|(num, _, _)| *num);
            shared.iter().map(|(_, _, w)| w.clone()).collect::<Vec<_>>()
        } else {
            vec![own_window]
        };
        let Ok(snapshot) = WorkspaceSnapshot::from_windows(windows) else {
            return;
        };
        if let Err(error) = WorkspaceStore::at(self.store.root()).save(&snapshot) {
            self.layout_error = Some(error.to_string());
        }
    }

    /// Points the screen at the pane the layout says is active.
    pub(super) fn sync_layout_focus(&mut self, cx: &mut Context<Self>) {
        self.active = self.workspace.layout().active_session();
        self.stop_inactive_line_senders(cx);
        if let Some(id) = self.active {
            self.focus_pane(id, cx);
        } else {
            self.focus_return = None;
            self.restore_focus_pending = true;
        }
        self.monitor_on_active_session_changed(cx);
        cx.notify();
    }

    /// Shows the tab the layout just selected.
    pub(super) fn show_layout_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.workspace.layout().active_session() {
            if self.pane_for(id).is_some() || self.desktop_for(id).is_some() {
                self.activate_in(id, window, cx);
                return;
            }
            if self.has_session_form(id) {
                if self.workspace.destination() != Destination::LocalShells {
                    self.workspace.select(Destination::LocalShells);
                    self.workspace
                        .set_context(shellune_core::PanelSection::None);
                }
                self.focus_attempt(id, cx);
                self.focus_remote_form_in(window, cx);
                self.monitor_on_active_session_changed(cx);
                return;
            }
            if self.form_session.is_some() && self.form_session != Some(id) {
                self.park_focused_form();
                self.form_session = None;
            }
            self.active = Some(id);
            self.session_terminal = true;
            self.showing_connection_form = false;
            self.focus_return = None;
            self.stop_inactive_line_senders(cx);
            self.monitor_on_active_session_changed(cx);
            let handle = self.destination_focus(self.workspace.destination()).clone();
            window.focus(&handle);
            cx.notify();
            return;
        }
        if self.form_session.is_some() {
            self.park_focused_form();
            self.form_session = None;
        }
        self.active = None;
        self.session_terminal = true;
        self.showing_connection_form = false;
        self.focus_return = None;
        if self.workspace.destination() != Destination::LocalShells {
            self.workspace.select(Destination::LocalShells);
        }
        self.stop_inactive_line_senders(cx);
        self.monitor_on_active_session_changed(cx);
        let handle = self.destination_focus(self.workspace.destination()).clone();
        window.focus(&handle);
        cx.notify();
    }

    /// A tab is a cycle stop when it has a terminal or a pane that is still waiting.
    ///
    /// A session that is only connecting has no terminal yet, so the cycle steps
    /// over it instead of landing on an empty form.
    pub(super) fn layout_tab_is_shown(&self, index: usize) -> bool {
        let Some(tab) = self.workspace.layout().tabs().get(index) else {
            return false;
        };
        if node_has_pending(tab.root()) {
            return true;
        }
        sessions_in_node(tab.root())
            .iter()
            .any(|id| self.pane_for(*id).is_some() || self.desktop_for(*id).is_some())
    }

    /// Splits the active pane. A local split starts the same shell. A remote split
    /// waits: it does not dial, so it cannot run a ProxyCommand.
    pub(super) fn split_active(
        &mut self,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.workspace.layout().active_pane() else {
            return;
        };
        let Some(leaf) = self
            .workspace
            .layout()
            .leaves()
            .into_iter()
            .find(|leaf| leaf.id() == pane)
            .cloned()
        else {
            return;
        };
        if let Some(id) = leaf.session() {
            let Some(session) = self.workspace.session(id) else {
                return;
            };
            match session.kind().clone() {
                SessionKind::Local { shell } => {
                    let Some(shell) = self.shell_of_session(id, shell) else {
                        return;
                    };
                    if !self.workspace.arm_split(axis) {
                        return;
                    }
                    self.start_shell_from(shell, Some(id), cx);
                }
                SessionKind::Remote { host } => {
                    if !self.try_split_remote_multiplexed(id, host, axis, Some(window), cx) {
                        self.workspace
                            .layout_mut()
                            .split_pending(axis, PaneTarget::remote(host));
                        self.present_active_pane(window, cx);
                        self.checkpoint_layout();
                    }
                }
                // A desktop or serial tab splits into a waiting pane of its own
                // protocol: a split records a target, it does not connect or open one.
                SessionKind::Rdp { host } => {
                    self.workspace
                        .layout_mut()
                        .split_pending(axis, PaneTarget::rdp(host));
                    self.present_active_pane(window, cx);
                    self.checkpoint_layout();
                }
                SessionKind::Vnc { host } => {
                    self.workspace
                        .layout_mut()
                        .split_pending(axis, PaneTarget::vnc(host));
                    self.present_active_pane(window, cx);
                    self.checkpoint_layout();
                }
                SessionKind::Serial { host } => {
                    self.workspace
                        .layout_mut()
                        .split_pending(axis, PaneTarget::serial(host));
                    self.present_active_pane(window, cx);
                    self.checkpoint_layout();
                }
                SessionKind::Telnet { host } => {
                    self.workspace
                        .layout_mut()
                        .split_pending(axis, PaneTarget::telnet(host));
                    self.present_active_pane(window, cx);
                    self.checkpoint_layout();
                }
            }
            return;
        }
        let target = leaf.target().clone();
        self.workspace.layout_mut().split_pending(axis, target);
        self.present_active_pane(window, cx);
        self.checkpoint_layout();
    }

    /// Asks what opens beside the pane of session `id`, in the launcher armed for a split
    /// along `axis`. The pane is focused first, so the split is that pane's.
    ///
    /// The request comes from the pane without a window, so the launcher, which takes the
    /// keyboard, opens once the window is free.
    pub(super) fn choose_split_of(
        &mut self,
        id: SessionId,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.window_handle else {
            return;
        };
        let target = match axis {
            SplitAxis::LeftRight => super::LauncherTarget::SplitRight,
            SplitAxis::TopBottom => super::LauncherTarget::SplitDown,
        };
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_root, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.workspace.layout_mut().focus_session(id) {
                        view.active = Some(id);
                        view.stop_inactive_line_senders(cx);
                    }
                    view.open_launcher_for(target, window, cx);
                });
            });
        });
    }

    pub(super) fn split_session_pane(
        &mut self,
        id: SessionId,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        let _ = self.workspace.layout_mut().focus_session(id);
        self.active = self.workspace.layout().active_session();
        self.stop_inactive_line_senders(cx);
        let Some(session) = self.workspace.session(id) else {
            return;
        };
        match session.kind().clone() {
            SessionKind::Local { shell } => {
                let Some(shell) = self.shell_of_session(id, shell) else {
                    return;
                };
                if !self.workspace.arm_split(axis) {
                    return;
                }
                self.start_shell_from(shell, Some(id), cx);
            }
            SessionKind::Remote { host } => {
                if self.form_session.is_some() {
                    self.park_focused_form();
                    self.form_session = None;
                }
                self.showing_connection_form = false;
                if !self.try_split_remote_multiplexed(id, host, axis, None, cx) {
                    self.workspace
                        .layout_mut()
                        .split_pending(axis, PaneTarget::remote(host));
                    self.sync_layout_focus(cx);
                    self.focus_return = None;
                    self.restore_focus_pending = true;
                    self.checkpoint_layout();
                    cx.notify();
                }
            }
            SessionKind::Rdp { host } => {
                if self.form_session.is_some() {
                    self.park_focused_form();
                    self.form_session = None;
                }
                self.showing_connection_form = false;
                self.workspace
                    .layout_mut()
                    .split_pending(axis, PaneTarget::rdp(host));
                self.sync_layout_focus(cx);
                self.focus_return = None;
                self.restore_focus_pending = true;
                self.checkpoint_layout();
                cx.notify();
            }
            SessionKind::Vnc { host } => {
                if self.form_session.is_some() {
                    self.park_focused_form();
                    self.form_session = None;
                }
                self.showing_connection_form = false;
                self.workspace
                    .layout_mut()
                    .split_pending(axis, PaneTarget::vnc(host));
                self.sync_layout_focus(cx);
                self.focus_return = None;
                self.restore_focus_pending = true;
                self.checkpoint_layout();
                cx.notify();
            }
            SessionKind::Serial { host } => {
                if self.form_session.is_some() {
                    self.park_focused_form();
                    self.form_session = None;
                }
                self.showing_connection_form = false;
                self.workspace
                    .layout_mut()
                    .split_pending(axis, PaneTarget::serial(host));
                self.sync_layout_focus(cx);
                self.focus_return = None;
                self.restore_focus_pending = true;
                self.checkpoint_layout();
                cx.notify();
            }
            SessionKind::Telnet { host } => {
                if self.form_session.is_some() {
                    self.park_focused_form();
                    self.form_session = None;
                }
                self.showing_connection_form = false;
                self.workspace
                    .layout_mut()
                    .split_pending(axis, PaneTarget::telnet(host));
                self.sync_layout_focus(cx);
                self.focus_return = None;
                self.restore_focus_pending = true;
                self.checkpoint_layout();
                cx.notify();
            }
        }
    }

    /// Attempts to open a sibling PTY shell directly over the active SSH pane's
    /// [`shellune_ssh::SharedSshTransport`] without re-authenticating (R10).
    ///
    /// Returns `true` when a live multiplexed sibling pane was opened, or `false` when
    /// callers should fall back to a pending split pane (with diagnostics when a live
    /// transport explicitly refused channel opening).
    fn try_split_remote_multiplexed(
        &mut self,
        source_session: SessionId,
        host_id: shellune_core::HostId,
        axis: SplitAxis,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source) = self
            .panes
            .iter()
            .find(|open| open.tag.session == source_session)
        else {
            return false;
        };
        let Some(transport) = source
            .content
            .terminal()
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
        else {
            return false;
        };
        // The new shell uses the existing transport, even if the user
        // edited its saved host or a jump after opening this tab.
        let target = source.target.clone();
        let resume = source.resume.clone();
        let host_record = self.book.host(host_id).cloned().or_else(|| {
            self.unsaved
                .iter()
                .find(|(s, _)| *s == source_session)
                .map(|(_, h)| h.clone())
        });
        let Some(host_cfg) = host_record else {
            return false;
        };
        let is_unsaved = self.book.host(host_id).is_none();
        let zh = self.workspace.locale() == crate::app::copy::Locale::Chinese;
        if !transport.is_alive() {
            self.toast(
                crate::app::theme::Tone::Warning,
                if zh {
                    "原 SSH 连接正在断开或已关闭，已降级为独立连接窗格"
                } else {
                    "SSH transport is no longer open; opened an independent connect pane"
                },
                None,
                cx,
            );
            return false;
        }
        let grid = shellune_terminal::GridSize::initial();
        let pty = shellune_ssh::PtySize::new(
            u32::try_from(grid.cols).unwrap_or(100),
            u32::try_from(grid.rows).unwrap_or(30),
        );
        let shell_session = match transport.open_additional_shell(pty, None) {
            Ok(session) => session,
            Err(reason) => {
                self.toast(
                    crate::app::theme::Tone::Warning,
                    if zh {
                        "无法复用现有 SSH 连接分屏，已降级为独立连接"
                    } else {
                        "Could not multiplex split pane on SSH transport; use independent connect"
                    },
                    Some(reason),
                    cx,
                );
                return false;
            }
        };
        if !self.workspace.arm_split(axis) {
            return false;
        }
        let negotiated = shell_session.negotiated_security();
        let registered = self.workspace.register_remote_session(&host_cfg);
        let new_id = registered.id();
        let tag = registered.tag();
        if is_unsaved {
            self.unsaved.push((new_id, host_cfg.clone()));
        }
        if !negotiated.is_empty() {
            self.session_security.insert(new_id, negotiated);
        }
        let font_size = self.workspace.local_font_size();
        let locale = self.workspace.locale();
        let mode = self.workspace.layout().session_mode(new_id);
        let terminal_appearance = self.terminal_appearance_now(cx);
        let pane = cx.new(move |pane_cx| {
            let mut pane = crate::app::terminal::TerminalPane::start_shared_shell(
                shell_session,
                tag,
                target,
                grid,
                font_size,
                terminal_appearance,
                locale,
                pane_cx,
            );
            pane.apply_presentation(mode);
            pane
        });
        self.workspace.session_verified_and_authenticated(new_id);
        self.workspace.session_connected(new_id);
        self.attach_terminal_with_identity(tag, pane, true, resume, cx);
        if let Some(window) = window {
            self.activate_in(new_id, window, cx);
        } else {
            self.activate(new_id, cx);
        }
        self.checkpoint_layout();
        cx.notify();
        true
    }

    /// The whole shell entry a live local session starts again with, for a split or
    /// a reconnect: the entry it was started with - arguments, working directory and
    /// environment included - whatever its tab is called now (R6).
    pub(super) fn shell_of_session(
        &self,
        id: SessionId,
        program: Option<String>,
    ) -> Option<LocalShell> {
        if let Some(entry) = self.workspace.local_entry(id) {
            return Some(entry.clone());
        }
        let title = self
            .workspace
            .session(id)
            .map(|session| session.title().to_owned());
        self.shell_for_target(program, None, title.as_deref())
    }

    /// The shell entry a waiting local pane starts with (R6).
    ///
    /// A restored layout keeps the program and, when the program alone does not say
    /// which entry it was, the profile name: the entry is found by that name first -
    /// which tells two WSL distributions in one tab apart - then by the name the tab
    /// was saved under together with the program, and else by the program alone. A
    /// program this machine lists no entry for starts bare, named after itself.
    fn shell_for_target(
        &self,
        program: Option<String>,
        profile: Option<&str>,
        name: Option<&str>,
    ) -> Option<LocalShell> {
        if let Some(entry) =
            profile.and_then(|profile| self.workspace.shell_profile(profile, program.as_deref()))
        {
            return Some(entry.clone());
        }
        if let Some(program) = program.filter(|program| !program.trim().is_empty()) {
            if let Some(entry) = self.workspace.shell_entry(name, &program) {
                return Some(entry.clone());
            }
            return Some(LocalShell::new(program.clone(), program));
        }
        self.workspace.selected_shell().cloned()
    }

    /// The shell entry a waiting pane with a local `target` starts with (R6).
    fn shell_for_local_leaf(&self, pane: PaneId, target: &PaneTarget) -> Option<LocalShell> {
        let PaneTarget::Local { shell, profile } = target else {
            return None;
        };
        let title = self.pane_tab_title(pane);
        self.shell_for_target(shell.clone(), profile.as_deref(), title.as_deref())
    }

    /// The automatic title of the tab that holds `pane`: the name of the shell or
    /// host it was saved under.
    fn pane_tab_title(&self, pane: PaneId) -> Option<String> {
        self.workspace.layout().tabs().iter().find_map(|tab| {
            let mut leaves = Vec::new();
            collect_leaves(tab.root(), &mut leaves);
            leaves
                .iter()
                .any(|leaf| leaf.id() == pane)
                .then(|| tab.title().to_owned())
        })
    }

    /// Moves keyboard focus to the neighbour and gives that pane the keys.
    pub(super) fn focus_direction(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.layout_mut().focus_neighbor(direction) {
            self.present_active_pane(window, cx);
        }
    }

    /// Grows or shrinks only the split that directly holds the active pane.
    pub(super) fn resize_direction(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.layout_mut().resize_active(direction, 500) {
            self.present_active_pane(window, cx);
            self.checkpoint_layout();
        }
    }

    /// Swaps the active pane with its neighbour. The keys follow the pane.
    pub(super) fn move_direction(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.layout_mut().move_active(direction) {
            self.present_active_pane(window, cx);
            self.checkpoint_layout();
        }
    }

    pub(super) fn toggle_active_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.layout_mut().toggle_zoom() {
            self.present_active_pane(window, cx);
            self.checkpoint_layout();
            cx.notify();
        }
    }

    fn zoom_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.layout().active_pane() != Some(pane) {
            let _ = self.workspace.layout_mut().focus_pane(pane);
        }
        if self.workspace.layout_mut().toggle_zoom() {
            self.present_active_pane(window, cx);
            self.checkpoint_layout();
            cx.notify();
        }
    }

    /// Moves the active tab by one place and remembers the order.
    pub(super) fn reorder_active_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.workspace.layout_mut().reorder_active(delta) {
            self.sync_layout_focus(cx);
            self.checkpoint_layout();
        }
    }

    /// Moves the tab that holds `id`.
    pub(super) fn reorder_tab(&mut self, id: SessionId, delta: isize, cx: &mut Context<Self>) {
        if self.workspace.layout_mut().focus_session(id) {
            self.reorder_active_tab(delta, cx);
        }
    }

    pub(super) fn reorder_tab_by_id(&mut self, tab: TabId, delta: isize, cx: &mut Context<Self>) {
        let prev_active = self.workspace.layout().active_tab().map(|t| t.id());
        let Some(index) = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|candidate| candidate.id() == tab)
        else {
            return;
        };
        let _ = self.workspace.layout_mut().select_index(index);
        if self.workspace.layout_mut().reorder_active(delta) {
            if let Some(prev) = prev_active
                && prev != tab
                && let Some(prev_idx) = self
                    .workspace
                    .layout()
                    .tabs()
                    .iter()
                    .position(|candidate| candidate.id() == prev)
            {
                let _ = self.workspace.layout_mut().select_index(prev_idx);
            }
            self.sync_layout_focus(cx);
            self.checkpoint_layout();
            cx.notify();
        }
    }

    /// Live-merges another tab's entire pane tree into the active tab beside the
    /// active pane without disconnecting any session (R9).
    pub(crate) fn merge_tab_into_active_split(
        &mut self,
        source_tab: TabId,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.workspace.merge_tab_into_active_split(source_tab, axis) {
            return false;
        }
        self.settle_broadcasts(cx);
        self.present_active_pane(window, cx);
        self.checkpoint_layout();
        cx.notify();
        true
    }

    /// Merges a dragged tab into the edge drop zone previewed over the active terminal (R4).
    pub(super) fn merge_tab_into_drop_zone(
        &mut self,
        source_tab: TabId,
        zone: super::TabDropZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.merge_tab_into_active_split(source_tab, zone.axis(), window, cx) {
            return false;
        }
        match zone {
            super::TabDropZone::Left => self.move_direction(Direction::Left, window, cx),
            super::TabDropZone::Top => self.move_direction(Direction::Up, window, cx),
            super::TabDropZone::Right | super::TabDropZone::Bottom => {}
        }
        true
    }

    /// The pane the menu of tab `tab` detaches: the one with the keyboard when the tab is
    /// on screen, otherwise the one the tab is known by. `None` for a tab of one pane,
    /// which already is a tab of its own.
    pub(super) fn detachable_pane(&self, tab: TabId) -> Option<PaneId> {
        fn first_leaf(node: &Node) -> PaneId {
            match node {
                Node::Leaf(leaf) => leaf.id(),
                Node::Split { first, .. } => first_leaf(first),
            }
        }
        let layout = self.workspace.layout();
        let index = layout.tabs().iter().position(|entry| entry.id() == tab)?;
        let entry = &layout.tabs()[index];
        if entry.pane_count() < 2 {
            return None;
        }
        if layout.active_tab_id() == Some(tab)
            && let Some(pane) = layout.active_pane()
        {
            return Some(pane);
        }
        layout
            .anchor_of(index)
            .and_then(|anchor| {
                layout
                    .leaves()
                    .into_iter()
                    .find(|leaf| leaf.session() == Some(anchor))
                    .map(|leaf| leaf.id())
            })
            .or_else(|| Some(first_leaf(entry.root())))
    }

    /// Detaches one pane from a multi-pane tab into a new independent tab without
    /// disconnecting its session (R9).
    pub(super) fn detach_pane_to_tab(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let new_tab = self.workspace.detach_pane_to_tab(pane)?;
        self.settle_broadcasts(cx);
        self.present_active_pane(window, cx);
        self.checkpoint_layout();
        cx.notify();
        Some(new_tab)
    }

    fn present_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.workspace.layout().active_session();
        self.active = session;
        self.stop_inactive_line_senders(cx);
        if self.workspace.layout().has_tabs() {
            self.session_terminal = true;
        }
        if let Some(id) = session
            && (self.pane_for(id).is_some() || self.desktop_for(id).is_some())
        {
            if self.form_session.is_some() && self.form_session != Some(id) {
                self.park_focused_form();
                self.form_session = None;
            }
            self.showing_connection_form = false;
            // Moving the keyboard to a pane is looking at that pane's tab, so whatever
            // the tab was marked for has been seen — also when the tab was already on
            // screen and only the focused pane changed (R7).
            self.clear_viewed_attention(cx);
            let handle = self
                .pane_for(id)
                .map(|pane| pane.read(cx).focus_handle().clone())
                .or_else(|| {
                    self.desktop_for(id)
                        .map(|pane| pane.read(cx).focus_handle().clone())
                });
            if let Some(handle) = handle {
                self.focus_return = Some(handle.downgrade());
                window.focus(&handle);
            } else {
                self.focus_return = None;
            }
            self.monitor_on_active_session_changed(cx);
            cx.notify();
            return;
        }
        if let Some(id) = session
            && self.has_session_form(id)
        {
            self.focus_attempt(id, cx);
            self.focus_remote_form_in(window, cx);
            self.monitor_on_active_session_changed(cx);
            return;
        }
        if self.form_session.is_some() {
            self.park_focused_form();
            self.form_session = None;
        }
        self.showing_connection_form = false;
        self.clear_viewed_attention(cx);
        self.focus_return = None;
        self.monitor_on_active_session_changed(cx);
        let handle = self.destination_focus(self.workspace.destination()).clone();
        window.focus(&handle);
        cx.notify();
    }

    /// Closes the whole tab that holds `id`, including panes that have no session yet.
    pub(super) fn request_close_tab_anchor(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Some(index) = self.tab_index_of(id) else {
            self.request_close_session(id, cx);
            return;
        };
        self.close_tab_indexes(cx, |candidate| candidate == index);
    }

    /// Closes every tab except the one that holds `id`.
    pub(super) fn close_other_tabs(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let keep = self.tab_index_of(id);
        self.close_tab_indexes(cx, |index| keep != Some(index));
    }

    /// Closes tabs to the right of the one that holds `id`.
    pub(super) fn close_tabs_after(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let keep = self.tab_index_of(id);
        self.close_tab_indexes(cx, |index| keep.is_some_and(|keep| index > keep));
    }

    pub(super) fn close_tab_by_id(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(index) = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|candidate| candidate.id() == tab)
        else {
            return;
        };
        self.close_tab_indexes(cx, |candidate| candidate == index);
    }

    pub(super) fn close_other_tabs_by_id(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let keep = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|candidate| candidate.id() == tab);
        self.close_tab_indexes(cx, |index| keep != Some(index));
    }

    pub(super) fn close_tabs_after_by_id(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let keep = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|candidate| candidate.id() == tab);
        self.close_tab_indexes(cx, |index| keep.is_some_and(|keep| index > keep));
    }

    pub(super) fn pending_tab_can_connect(&self, tab: TabId) -> bool {
        let Some(tab) = self.workspace.layout().tab(tab) else {
            return false;
        };
        let mut leaves = Vec::new();
        collect_leaves(tab.root(), &mut leaves);
        leaves
            .into_iter()
            .any(|leaf| leaf.is_pending() && leaf.mark().is_none())
    }

    pub(super) fn connect_pending_tab_from_menu(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|candidate| candidate.id() == tab)
        else {
            return;
        };
        self.select_tab(index, window, cx);
        if !self.waiting_local_panes().is_empty() {
            self.connect_waiting_local_panes(window, cx);
            return;
        }
        let first_pane = self.workspace.layout().tab(tab).and_then(|t| {
            let mut leaves = Vec::new();
            collect_leaves(t.root(), &mut leaves);
            leaves
                .into_iter()
                .find(|leaf| leaf.is_pending() && leaf.mark().is_none())
                .map(|leaf| leaf.id())
        });
        if let Some(pane) = first_pane {
            self.connect_leaf(pane, Some(window), cx);
        }
    }

    pub(super) fn pending_tab_can_duplicate(&self, tab: TabId) -> bool {
        let Some(tab) = self.workspace.layout().tab(tab) else {
            return false;
        };
        let mut leaves = Vec::new();
        collect_leaves(tab.root(), &mut leaves);
        let Some(leaf) = leaves.first() else {
            return false;
        };
        if leaf.mark().is_some() {
            return false;
        }
        match leaf.target() {
            PaneTarget::Local { shell, profile } => self
                .shell_for_target(shell.clone(), profile.as_deref(), Some(tab.title()))
                .is_some(),
            PaneTarget::Remote { host } => self.book.host(*host).is_some(),
            PaneTarget::Rdp { host }
            | PaneTarget::Vnc { host }
            | PaneTarget::Serial { host }
            | PaneTarget::Telnet { host } => self.book.connection(*host).is_some(),
        }
    }

    pub(super) fn duplicate_pending_tab(
        &mut self,
        tab: TabId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((target, title)) = self.workspace.layout().tab(tab).and_then(|t| {
            let mut leaves = Vec::new();
            collect_leaves(t.root(), &mut leaves);
            leaves
                .first()
                .filter(|leaf| leaf.mark().is_none())
                .map(|leaf| (leaf.target().clone(), t.title().to_owned()))
        }) else {
            return;
        };
        self.workspace.clear_armed();
        if self.workspace.destination() != Destination::LocalShells {
            self.workspace.select(Destination::LocalShells);
        }
        self.session_terminal = true;
        match target {
            PaneTarget::Local { shell, profile } => {
                if let Some(shell) = self.shell_for_target(shell, profile.as_deref(), Some(&title))
                {
                    self.start_shell(shell, cx);
                }
            }
            PaneTarget::Remote { host } => {
                if let Some(saved) = self.book.host(host).cloned() {
                    self.open_remote_duplicate(&saved, false, cx);
                }
            }
            PaneTarget::Rdp { host }
            | PaneTarget::Vnc { host }
            | PaneTarget::Serial { host }
            | PaneTarget::Telnet { host } => {
                if self.book.connection(host).is_some() {
                    self.connect_saved_connection(host, cx);
                }
            }
        }
    }

    fn tab_index_of(&self, id: SessionId) -> Option<usize> {
        self.workspace
            .layout()
            .tabs()
            .iter()
            .position(|tab| sessions_in_node(tab.root()).contains(&id))
    }

    fn close_tab_indexes(&mut self, cx: &mut Context<Self>, drop_index: impl Fn(usize) -> bool) {
        let ids: Vec<TabId> = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .enumerate()
            .filter(|(index, _)| drop_index(*index))
            .map(|(_, tab)| tab.id())
            .collect();
        self.close_tab_ids(ids, false, cx);
    }

    /// Closes the named tabs; a locked tab asks once before anything closes (R7).
    fn close_tab_ids(&mut self, ids: Vec<TabId>, confirmed: bool, cx: &mut Context<Self>) {
        if ids.is_empty() {
            self.sync_layout_focus(cx);
            self.checkpoint_layout();
            cx.notify();
            return;
        }
        if !confirmed {
            let mut closing_sessions = Vec::new();
            let mut any_locked = false;
            for id in &ids {
                if let Some(tab) = self.workspace.layout().tab(*id) {
                    if tab.locked() {
                        any_locked = true;
                    }
                    closing_sessions.extend(tab.session_ids());
                }
            }
            if any_locked {
                self.closing_locked = Some(LockedTabClose {
                    tabs: ids,
                    sessions: closing_sessions,
                    close_tabs: true,
                });
                cx.notify();
                return;
            }
        }
        let tabs: Vec<(TabId, Vec<SessionId>)> = ids
            .iter()
            .filter_map(|id| {
                self.workspace
                    .layout()
                    .tab(*id)
                    .map(|tab| (*id, tab.session_ids()))
            })
            .collect();
        let mut sessions = Vec::new();
        for (tab, in_tab) in tabs {
            // A transfer or a forward still has to be confirmed, so that session's
            // tab stays until the user answers. Waiting panes on the named tab do
            // not stay with it.
            let busy = in_tab.iter().any(|id| self.close_needs_confirmation(*id));
            if busy {
                // Remember the whole tab before any pane is closed, so a split tab
                // with a busy pane can still be reopened with its original layout.
                if let Some(snapshot) = self.capture_closed_tab(tab, cx) {
                    self.pending_tab_snapshots.insert(tab, snapshot);
                }
                self.workspace.layout_mut().drop_pending_on_tab(tab);
                sessions.extend(in_tab);
            } else {
                self.pending_tab_snapshots.remove(&tab);
                self.remember_closed_tab(tab, cx);
                sessions.extend(self.workspace.layout_mut().take_tab(tab));
            }
        }
        if sessions.is_empty() {
            self.sync_layout_focus(cx);
            self.checkpoint_layout();
            cx.notify();
            return;
        }
        self.sync_layout_focus(cx);
        self.checkpoint_layout();
        self.close_sessions(sessions, cx);
    }

    /// Closes the locked tabs the confirmation listed (R7).
    pub(super) fn confirm_locked_tabs_close(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.closing_locked.take() else {
            return;
        };
        if pending.close_tabs {
            self.close_tab_ids(pending.tabs, true, cx);
            return;
        }
        for id in pending.sessions {
            if self.workspace.session(id).is_none() {
                continue;
            }
            if self.close_needs_confirmation(id) {
                if self.closing.is_none() {
                    self.closing = Some(id);
                } else if self.closing != Some(id) && !self.closing_queue.contains(&id) {
                    self.closing_queue.push_back(id);
                }
            } else {
                self.close_session(id, cx);
            }
        }
        cx.notify();
    }

    /// Leaves the locked tabs open (R7).
    pub(super) fn cancel_locked_tabs_close(&mut self, cx: &mut Context<Self>) {
        if self.closing_locked.take().is_some() {
            cx.notify();
        }
    }

    /// The active tab, or the pending layout, drawn as a tree.
    pub(super) fn layout_terminal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        let mut column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            // A page with no terminal on it - a connection being set up - shows this
            // floor.
            .bg(theme::swatch(palette::CANVAS))
            .relative();
        if let Some(reason) = &self.local_error {
            column = column.child(
                div()
                    .flex_none()
                    .px(metrics.space(spacing::SNUG))
                    .pt(metrics.space(spacing::TIGHT))
                    .child(self.notice_line(reason.clone(), Tone::Danger)),
            );
        }
        // A connection being set up in its tab is the whole page: its card states the
        // progress, the question or the failure once, so no banner repeats it above.
        if self.connection_inline()
            && !self.connection_behind_screen()
            && let Some(page) = self.connection_page(cx)
        {
            return column
                .child(page)
                .children(self.standalone_session_bar(cx))
                .children(self.focus_mode_exit_pill(cx));
        }
        column = column.children(self.layout_status_banners());
        let session_id = if self.workspace.layout().active_tab().is_some() {
            self.workspace.layout().active_session()
        } else {
            self.active
        };
        // The session's own identity, state and actions are the window's head (R12);
        // only what the head cannot hold - a failed bridge, the result of a save -
        // is drawn here, above the terminal it belongs to.
        for notice in self.session_notices(session_id, window, cx) {
            // The notice already supplies its own padding.
            column = column.child(div().flex_none().child(notice));
        }
        let files = session_id
            .filter(|id| self.files.is_open(*id) && !self.files_hosted_in_bottom_drawer());
        // Why the session ended is laid over its own terminal while that terminal is on
        // screen (the pane draws it, see `leaf_view`), and over the session's place when
        // it has no terminal at all. Only a page that shows something else in the
        // terminal's place - a remote desktop's own surface, or the files in a window
        // too narrow to dock them - still states it above, as a card of its own (R3).
        let tree_shown = files.is_none() || self.files_docked();
        let desktop = session_id.is_some_and(|id| self.desktop_for(id).is_some());
        // A remote desktop that has not shown a first frame renders its own centred
        // status card; stacking the top status banner above it would duplicate the
        // error and next step (ADR-5, R5). Once a frame has been painted, the last
        // frame stays visible and the single top banner states why it ended.
        let desktop_without_picture = session_id
            .and_then(|id| self.desktop_for(id))
            .is_some_and(|pane| pane.read(cx).surface().is_empty());
        let overlaid = tree_shown && !desktop;
        let banner = (!overlaid && !desktop_without_picture)
            .then_some(session_id)
            .flatten()
            .filter(|id| self.pane_for(*id).is_some() || self.desktop_for(*id).is_some())
            .and_then(|id| self.status_banner(id, cx));
        // A remote desktop draws no banner of its own, so it is handed the first control
        // of the one above it: Tab reaches the banner from a session that ended, as it
        // does from a terminal (ADR-6).
        if let Some(pane) = session_id.and_then(|id| self.desktop_for(id)) {
            let focus = banner.as_ref().map(|(_, focus)| focus.clone());
            pane.read(cx).set_banner_focus(focus);
        }
        // One bar stands under the whole tab and speaks for the session in front. Every
        // other desktop on screen says for itself that it is not encrypted.
        let bar_drawn = !self.focus_mode && self.desktop_fullscreen.is_none();
        for open in &self.panes {
            if let Some(pane) = open.content.desktop() {
                pane.read(cx).set_encryption_named_below(
                    bar_drawn && self.bar_session() == Some(open.tag.session),
                );
            }
        }
        if let Some((banner, _)) = banner {
            // The files have the terminal's place, or a remote desktop draws its own
            // card where the picture was: the banner stands above them (ADR-6, ADR-7).
            column = column.children(banner);
        } else if !overlaid
            && !desktop
            && let Some(notice) = self.active_failure_notice(session_id, cx)
        {
            column = column.child(
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .px(metrics.space(spacing::SNUG))
                    .pt(metrics.space(spacing::SNUG))
                    // Room for the card's floating shadow: the page under it is painted
                    // after it and would cut the shadow off in a hard line (R6).
                    .pb(metrics.space(spacing::LOOSE))
                    .child(notice),
            );
        }
        if let Some(tree) = self.active_tab_tree(cx) {
            column =
                column.child(self.compose_terminal_workbench_body(session_id, tree, window, cx));
            let show_unified =
                !desktop || (!desktop_without_picture && self.desktop_fullscreen.is_none());
            if show_unified {
                column = column.children(self.unified_terminal_bottom_bar(cx));
            }
        } else if let Some(id) = files {
            column = column
                .child(self.files_view(id, window, cx))
                .children(self.unified_terminal_bottom_bar(cx));
        } else if let Some(id) = session_id
            && self.pane_for(id).is_none()
            && self.desktop_for(id).is_none()
            && self.workspace.session(id).is_some()
        {
            column = column.children(self.unified_terminal_bottom_bar(cx));
        }
        if self.split_drag.is_some() {
            column = column.child(self.split_drag_canvas(cx));
        }
        column = column
            .children(self.focus_mode_top_exit(cx))
            .children(self.focus_mode_exit_pill(cx));
        column
    }

    /// Low-interference top-edge hover zone to exit focus mode on every platform and
    /// session kind, including live RDP/VNC surfaces where the bottom-right pill is
    /// omitted to avoid covering remote window chrome.
    ///
    /// On active desktop sessions the zone anchors to the top-right (never spanning
    /// `left_0..right_0`) so the top-center remains unobstructed for `desktop.controls`
    /// and `desktop.controls.handle`.
    fn focus_mode_top_exit(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.focus_mode || self.desktop_fullscreen.is_some() {
            return None;
        }
        let session_id = if self.workspace.layout().active_tab().is_some() {
            self.workspace.layout().active_session()
        } else {
            self.active
        };
        let desktop_pane = session_id.and_then(|id| self.desktop_for(id));
        let live_desktop = desktop_pane.is_some_and(|pane| !pane.read(cx).surface().is_empty());
        // Live RDP/VNC surfaces must never mount hidden hitboxes over the remote OS
        // top edge; their exit cue is revealed dynamically with the floating toolbar
        // (via pointer-coordinate reveal zone in `DesktopPane::on_mouse_move`, R7).
        if live_desktop {
            return None;
        }
        let is_desktop = desktop_pane.is_some();
        let metrics = self.metrics();
        let ux = crate::app::copy::ux();
        let tooltip = match self.keymap.label("view.focus") {
            Some(shortcut) => format!("{} ({shortcut})", ux.focus_mode_exit),
            None => ux.focus_mode_exit.to_owned(),
        };
        let zone = div()
            .id("focus.mode.top.zone")
            .debug_selector(|| "focus.mode.top.zone".to_owned())
            .group("focus-top-exit")
            .flex()
            .items_start()
            .justify_center()
            .pt(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::BASE))
            .h(metrics.scale(FOCUS_EXIT_BAR_HEIGHT))
            .child(
                div()
                    .occlude()
                    .opacity(0.0)
                    .group_hover("focus-top-exit", |style| style.opacity(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .items_center()
                    .rounded(metrics.radius_medium())
                    .bg(theme::faded(theme::swatch(palette::CHROME), 0.92))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
                    .child(
                        crate::app::components::icon_label_button(
                            Icon::Restore,
                            ux.focus_mode_exit,
                            Variant::Ghost,
                            metrics,
                        )
                        .h(metrics.compact_control_height())
                        .id("focus.mode.top.exit")
                        .debug_selector(|| "focus.mode.top.exit".to_owned())
                        .tooltip(crate::app::components::tooltip(SharedString::from(tooltip)))
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.toggle_focus_mode(window, cx);
                            },
                        )),
                    ),
            );
        if is_desktop {
            Some(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .pr(metrics.space(spacing::TIGHT))
                    .flex()
                    .justify_end()
                    .child(zone),
            )
        } else {
            Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(zone),
            )
        }
    }

    /// Lightweight, discoverable corner affordance to leave focus mode without blocking
    /// authentication, certificate, failure banners or remote window controls (R1, R2).
    ///
    /// Live RDP/VNC surfaces omit a permanently resident floating pill so remote window
    /// chrome and hit targets are never occluded; focus mode is toggled via `view.focus`
    /// (`Alt+Shift+F` / `Opt+Shift+F`). Non-desktop and non-picture views anchor the
    /// exit control at the bottom-right with `.occlude()` and mouse-down propagation
    /// stopped so clicks never bleed through to the underlying pane.
    fn focus_mode_exit_pill(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.focus_mode || self.desktop_fullscreen.is_some() {
            return None;
        }
        let session_id = if self.workspace.layout().active_tab().is_some() {
            self.workspace.layout().active_session()
        } else {
            self.active
        };
        let live_desktop_pane = session_id
            .and_then(|id| self.desktop_for(id))
            .filter(|pane| !pane.read(cx).surface().is_empty())
            .cloned();
        if let Some(pane) = live_desktop_pane {
            if !pane.read(cx).controls_shown() {
                return None;
            }
            let metrics = self.metrics();
            let ux = crate::app::copy::ux();
            let label = match self.keymap.label("view.focus") {
                Some(shortcut) => format!("{} ({shortcut})", ux.focus_mode_exit),
                None => ux.focus_mode_exit.to_owned(),
            };
            let hover_pane = pane.clone();
            return Some(
                div()
                    .absolute()
                    .bottom(metrics.space(spacing::TIGHT))
                    .right(metrics.space(spacing::TIGHT))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .items_center()
                    .rounded(metrics.radius_medium())
                    .bg(theme::faded(theme::swatch(palette::CHROME), 0.92))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
                    .child(
                        crate::app::components::icon_label_button(
                            Icon::Restore,
                            SharedString::from(label.clone()),
                            Variant::Ghost,
                            metrics,
                        )
                        .min_h(metrics.hit_target())
                        .id("focus.mode.exit")
                        .debug_selector(|| "focus.mode.exit".to_owned())
                        .tooltip(crate::app::components::tooltip(SharedString::from(label)))
                        .on_hover(cx.listener(move |_this, hovered: &bool, _window, cx| {
                            hover_pane.update(cx, |p, cx| p.set_bar_hovered(*hovered, cx));
                        }))
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.toggle_focus_mode(window, cx);
                            },
                        )),
                    ),
            );
        }
        let metrics = self.metrics();
        let ux = crate::app::copy::ux();
        let tooltip = match self.keymap.label("view.focus") {
            Some(shortcut) => format!("{} ({shortcut})", ux.focus_mode_exit),
            None => ux.focus_mode_exit.to_owned(),
        };
        Some(
            div()
                .absolute()
                .bottom(metrics.space(spacing::TIGHT))
                .right(metrics.space(spacing::TIGHT))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .flex()
                .items_center()
                .rounded(metrics.radius_medium())
                .bg(theme::faded(theme::swatch(palette::CHROME), 0.92))
                .border_1()
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .child(
                    crate::app::components::icon_only_button(Icon::Restore, metrics)
                        .size(metrics.hit_target())
                        .id("focus.mode.exit")
                        .debug_selector(|| "focus.mode.exit".to_owned())
                        .tooltip(crate::app::components::tooltip(SharedString::from(tooltip)))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            cx.stop_propagation();
                            this.toggle_focus_mode(window, cx);
                        })),
                ),
        )
    }

    /// The one status of the session on screen, when it has ended (R17).
    ///
    /// The session record answers first: it is where a refused reconnect is written, so
    /// a notice read from the pane alone would keep stating the older problem. The pane
    /// is only asked while the record has not caught up with it, and either way the
    /// drawing comes from the same projection, so one session never shows two states.
    fn active_failure_notice(
        &self,
        id: Option<SessionId>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let id = id?;
        if let Some(status) = self.workspace.status(id)
            && status.phase() == crate::app::workspace::SessionPhase::Ended
        {
            return Some(self.failure_notice(id, &status, cx));
        }
        let failure = self
            .pane_for(id)
            .and_then(|pane| pane.read(cx).state().failure())
            .or_else(|| {
                self.desktop_for(id)
                    .and_then(|pane| pane.read(cx).phase().failure())
            })?;
        let status = crate::app::workspace::SessionStatus::ended(failure);
        Some(self.failure_notice(id, &status, cx))
    }

    /// A status card with its entrance: it rises into place once each time it appears
    /// for a session, and is simply there when motion is reduced (R3).
    ///
    /// Every place a card is shown holds it in a box that scrolls once the card is
    /// taller than the space it has, so the card keeps a press to itself but lets the
    /// wheel through to that box: over the card is where the pointer is when the user
    /// wants to read on (R3, R9).
    pub(super) fn entering_status_card(&self, id: SessionId, card: gpui::Div) -> gpui::AnyElement {
        // Only the card keeps the pointer; the slot it is centred in lets a press beside
        // it through to the grid.
        let card = crate::app::components::status_card_slot(
            card.block_mouse_except_scroll(),
            self.metrics(),
        );
        crate::app::theme::enter(
            card,
            SharedString::from(format!("session.status.enter.{id:?}")),
            crate::app::theme::Enter::Rise,
        )
    }

    /// A status card in the place of a terminal: centred on the terminal's floor while
    /// it fits, and in a pane shorter than the card held in a box no taller than the
    /// pane that scrolls from the card's headline down, so nothing of it is pushed out
    /// above the pane where no scroll reaches it (R3, R9).
    ///
    /// The same structure as the card over an ended terminal
    /// ([`crate::app::terminal::TerminalPane`]'s status overlay).
    pub(super) fn status_card_floor(
        &self,
        scroll_id: SharedString,
        card: Option<gpui::AnyElement>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .bg(theme::swatch(palette::CANVAS))
            .debug_selector(|| "pane.state".to_owned())
            .child(
                div()
                    .id(scroll_id)
                    .debug_selector(|| "pane.state.scroll".to_owned())
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .min_h_0()
                    .max_h_full()
                    .overflow_y_scroll()
                    .p(metrics.space(spacing::BASE))
                    .children(card),
            )
    }

    /// The card of a session that has no terminal on screen and has not ended: it is
    /// on its way, or it has nothing to show yet (R3).
    ///
    /// It states the session's one status, the same words the tab and the bar use
    /// (R17); while the connection is being made the emblem is the loading mark and the
    /// line under the headline says where the terminal will appear.
    pub(super) fn session_state_card(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let status = self.workspace.status(id);
        let starting = status
            .as_ref()
            .is_some_and(|status| status.phase() == crate::app::workspace::SessionPhase::Starting);
        // A start that comes up inside the floor draws no card at all.
        if starting
            && self
                .workspace
                .connection_wait(id)
                .is_some_and(|wait| !wait.due(cx))
        {
            // Give a new SSH tab an immediate, quiet destination line. A
            // fast connection still skips the full progress panel.
            let session = self.workspace.session(id)?;
            if !matches!(session.kind(), SessionKind::Remote { .. }) {
                return None;
            }
            let target = self.target_of(session);
            return Some(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "session.connecting.target".to_owned())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .text_size(metrics.label_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(crate::app::components::loading_indicator(metrics))
                            .child(strings.remote_connecting),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(target)),
                    ),
            );
        }
        let tone = status
            .as_ref()
            .map_or(Tone::Neutral, |status| status.tone());
        let (emblem, headline, detail) = if starting {
            (
                crate::app::components::loading_indicator(metrics),
                status
                    .as_ref()
                    .map(|status| status.headline(locale))
                    .unwrap_or_default(),
                crate::app::copy::ux()
                    .session_connecting_card_hint
                    .to_owned(),
            )
        } else {
            (
                crate::app::icons::icon(Icon::Terminal, metrics.icon_size(), tone.text())
                    .into_any_element(),
                strings.session_no_terminal.to_owned(),
                self.workspace
                    .session(id)
                    .map(|session| self.session_display_state(session, locale))
                    .unwrap_or_default(),
            )
        };
        Some(
            crate::app::components::status_card(
                tone,
                emblem,
                div()
                    .debug_selector(|| "session.state.headline".to_owned())
                    .child(SharedString::from(headline)),
                (!detail.is_empty()).then(|| div().child(SharedString::from(detail))),
                metrics,
            )
            .debug_selector(|| "session.state.card".to_owned()),
        )
    }

    fn layout_status_banners(&self) -> Vec<gpui::Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let mut banners = Vec::new();
        if let Some(reason) = &self.layout_error {
            banners.push(
                crate::app::components::banner(Tone::Danger, metrics)
                    .child(SharedString::from(reason.clone())),
            );
        }
        for notice in self.workspace.layout().notices() {
            let text = match notice {
                LayoutNotice::DanglingTab { .. } => strings.workspace_dangling_tab,
                LayoutNotice::DanglingPane { .. } => strings.workspace_dangling_pane,
            };
            banners.push(
                crate::app::components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "workspace.notice".to_owned())
                    .child(SharedString::from(text.to_owned())),
            );
        }
        banners
    }

    /// The panes of the active tab, or nothing when the window has no tab (R14).
    ///
    /// The docked file view needs the same tree the tab would draw on its own, so it is
    /// built here once instead of being copied into the branch that docks it.
    fn active_tab_tree(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let tab = self.workspace.layout().active_tab()?;
        let zoomed = tab.zoomed();
        let tree = if let Some(zoomed) = zoomed {
            self.zoomed_leaf(tab.root(), zoomed, cx)
        } else {
            self.layout_node(tab.root(), true, cx)
        };
        let view = cx.entity().downgrade();
        let drop_measure = gpui::canvas(
            move |bounds, _window, app| {
                let _ = view.update(app, |this, _cx| {
                    this.terminal_drop_bounds.set(Some(bounds));
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let drop_preview = self
            .tab_drag
            .filter(|drag| drag.active)
            .and_then(|drag| drag.split_drop_zone)
            .map(|zone| self.tab_split_drop_preview(zone));
        let pane_host = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(drop_measure)
            .child(tree)
            .children(drop_preview);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .children(self.broadcast_bar_view(cx))
                .child(pane_host)
                .into_any_element(),
        )
    }

    /// Translucent accent preview shown over the target half of the terminal area when
    /// dragging another tab onto a split edge drop zone (R4).
    fn tab_split_drop_preview(&self, zone: super::TabDropZone) -> gpui::Div {
        let metrics = self.metrics();
        let wb = crate::app::copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let (label, suffix) = match zone {
            super::TabDropZone::Left => (wb.tab_drop_split_left, "left"),
            super::TabDropZone::Right => (wb.tab_drop_split_right, "right"),
            super::TabDropZone::Top => (wb.tab_drop_split_top, "top"),
            super::TabDropZone::Bottom => (wb.tab_drop_split_bottom, "bottom"),
        };
        let accent = theme::swatch(palette::ACCENT);
        let fill = theme::faded(accent, 0.16);
        let mut rect = div()
            .absolute()
            .flex()
            .items_center()
            .justify_center()
            .m(metrics.space(spacing::HAIRLINE))
            .rounded(metrics.radius_medium())
            .bg(fill)
            .border_2()
            .border_color(accent)
            .debug_selector(move || format!("tab.drag.split_preview.{suffix}"));
        rect = match zone {
            super::TabDropZone::Left => rect.top_0().bottom_0().left_0().w(gpui::relative(0.5)),
            super::TabDropZone::Right => rect.top_0().bottom_0().right_0().w(gpui::relative(0.5)),
            super::TabDropZone::Top => rect.left_0().right_0().top_0().h(gpui::relative(0.5)),
            super::TabDropZone::Bottom => rect.left_0().right_0().bottom_0().h(gpui::relative(0.5)),
        };
        div()
            .absolute()
            .inset_0()
            .debug_selector(|| "tab.drag.split_preview".to_owned())
            .child(
                rect.child(
                    div()
                        .px(metrics.space(spacing::SNUG))
                        .py(metrics.space(spacing::HAIRLINE))
                        .rounded(metrics.radius_small())
                        .bg(theme::swatch(palette::SURFACE))
                        .border_1()
                        .border_color(accent)
                        .text_size(metrics.label_size())
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(label)),
                ),
            )
    }

    fn zoomed_leaf(&self, root: &Node, pane: PaneId, cx: &mut Context<Self>) -> gpui::Div {
        match find_node(root, pane) {
            Some(node) => self.layout_node(node, true, cx),
            None => self.layout_node(root, true, cx),
        }
    }

    fn layout_node(&self, node: &Node, active_tree: bool, cx: &mut Context<Self>) -> gpui::Div {
        match node {
            Node::Leaf(leaf) => self.leaf_view(leaf, active_tree, cx),
            Node::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => self.split_view(*id, *axis, *ratio, first, second, cx),
        }
    }

    fn split_view(
        &self,
        id: u64,
        axis: SplitAxis,
        ratio: u16,
        first: &Node,
        second: &Node,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        let fraction = f32::from(ratio) / 10_000.0;
        let across = matches!(axis, SplitAxis::LeftRight);
        let view = cx.entity().downgrade();
        let measure = gpui::canvas(
            move |bounds, _window, app| {
                let span = if across {
                    f32::from(bounds.size.width)
                } else {
                    f32::from(bounds.size.height)
                };
                if span > 1.0 {
                    let _ = view.update(app, |this, _cx| {
                        this.split_spans.borrow_mut().insert(id, span);
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let mut row = div().relative().flex().flex_1().min_w_0().min_h_0();
        row = if across { row } else { row.flex_col() };
        row.child(measure)
            .child(self.sized_child(self.layout_node(first, true, cx), fraction, across))
            .child(self.split_divider(id, axis, cx, metrics))
            .child(self.sized_child(self.layout_node(second, true, cx), 1.0 - fraction, across))
    }

    fn sized_child(&self, child: gpui::Div, fraction: f32, across: bool) -> gpui::Div {
        let fraction = fraction.clamp(0.01, 0.99);
        let child = child
            .flex_basis(gpui::relative(fraction))
            .flex_shrink()
            .min_w_0()
            .min_h_0();
        if across {
            child.min_w_0()
        } else {
            child.min_h_0()
        }
    }

    fn split_divider(
        &self,
        id: u64,
        axis: SplitAxis,
        cx: &mut Context<Self>,
        metrics: crate::app::theme::Metrics,
    ) -> gpui::Stateful<gpui::Div> {
        let across = matches!(axis, SplitAxis::LeftRight);
        let active_grip = self.split_hover_band == Some(id)
            || self.split_drag.is_some_and(|drag| drag.split == id)
            || self.split_focused_divider == Some(id);
        let dragging_or_focused = self.split_drag.is_some_and(|drag| drag.split == id)
            || self.split_focused_divider == Some(id);
        let divider_focus = self.divider_focus_handle(id, cx);
        let band = metrics.scale(DIVIDER_BAND);
        let grip_thickness = px(DIVIDER_GRIP_THICKNESS).min(band);
        // The band keeps a slim continuous drag strip with a 1px hairline at rest.
        // Hovering, dragging, or focusing draws a crisp in-band grip strictly within
        // `DIVIDER_BAND` so adjacent scrollbars and terminal text are never covered (R4).
        div()
            .id(SharedString::from(format!("pane.divider.{id}")))
            // The id is per split; the debug name stays one string so a test can
            // measure the band without knowing which split it belongs to.
            .debug_selector(|| "pane.divider".to_owned())
            .track_focus(&divider_focus)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .when(across, |bar| {
                bar.w(band).h_full().flex_col().cursor_col_resize()
            })
            .when(!across, |bar| bar.h(band).w_full().cursor_row_resize())
            .when(active_grip, |bar| {
                bar.bg(theme::swatch(palette::SURFACE_HOVER))
            })
            .when(!active_grip, |bar| bar.bg(theme::clear()))
            .child(
                div()
                    .absolute()
                    .bg(if dragging_or_focused {
                        theme::swatch(palette::ACCENT)
                    } else if active_grip {
                        theme::swatch(palette::BORDER_STRONG)
                    } else {
                        theme::swatch(palette::BORDER)
                    })
                    .when(across, |line| {
                        line.top_0()
                            .bottom_0()
                            .left((band - px(DIVIDER_LINE)) / 2.0)
                            .w(px(DIVIDER_LINE))
                    })
                    .when(!across, |line| {
                        line.left_0()
                            .right_0()
                            .top((band - px(DIVIDER_LINE)) / 2.0)
                            .h(px(DIVIDER_LINE))
                    })
                    .debug_selector(|| "pane.divider.line".to_owned()),
            )
            .when(active_grip, |bar| {
                bar.child(
                    div()
                        .rounded_full()
                        .bg(if dragging_or_focused {
                            theme::swatch(palette::ACCENT)
                        } else {
                            theme::swatch(palette::TEXT_MUTED)
                        })
                        .when(across, |grip| {
                            grip.w(grip_thickness).h(metrics.scale(DIVIDER_GRIP_LENGTH))
                        })
                        .when(!across, |grip| {
                            grip.h(grip_thickness).w(metrics.scale(DIVIDER_GRIP_LENGTH))
                        })
                        .debug_selector(|| "pane.divider.grip".to_owned()),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered && this.split_hover_band != Some(id) {
                    this.split_hover_band = Some(id);
                    cx.notify();
                } else if !*hovered && this.split_hover_band == Some(id) {
                    this.split_hover_band = None;
                    cx.notify();
                }
            }))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "left" if across => {
                            cx.stop_propagation();
                            this.nudge_split(id, Direction::Left, cx);
                        }
                        "right" if across => {
                            cx.stop_propagation();
                            this.nudge_split(id, Direction::Right, cx);
                        }
                        "up" if !across => {
                            cx.stop_propagation();
                            this.nudge_split(id, Direction::Up, cx);
                        }
                        "down" if !across => {
                            cx.stop_propagation();
                            this.nudge_split(id, Direction::Down, cx);
                        }
                        "tab" => {
                            let splits = this
                                .workspace
                                .layout()
                                .active_tab()
                                .map(|tab| all_split_ids(tab.root()))
                                .unwrap_or_default();
                            if splits.len() > 1
                                && let Some(pos) = splits.iter().position(|split| *split == id)
                            {
                                cx.stop_propagation();
                                let next = if event.keystroke.modifiers.shift {
                                    (pos + splits.len() - 1) % splits.len()
                                } else {
                                    (pos + 1) % splits.len()
                                };
                                let next_id = splits[next];
                                this.split_focused_divider = Some(next_id);
                                let handle = this.divider_focus_handle(next_id, cx);
                                window.focus(&handle);
                                cx.notify();
                            }
                        }
                        "escape" | "enter" => {
                            cx.stop_propagation();
                            this.split_focused_divider = None;
                            this.present_active_pane(window, cx);
                        }
                        _ => {}
                    }
                }),
            )
            .tooltip(crate::app::components::tooltip(
                crate::app::copy::ux().pane_divider_reset_hint,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        this.split_drag = None;
                        if this.workspace.layout_mut().set_split_ratio(id, 5000) {
                            this.checkpoint_layout();
                            cx.notify();
                        }
                    } else {
                        this.begin_split_drag(id, axis, event.position, cx);
                    }
                }),
            )
    }

    fn nudge_split(&mut self, split: u64, direction: Direction, cx: &mut Context<Self>) {
        let Some(ratio) = self
            .workspace
            .layout()
            .active_tab()
            .and_then(|tab| split_ratio(tab.root(), split))
        else {
            return;
        };
        let next = match direction {
            Direction::Right | Direction::Down => ratio.saturating_add(500),
            Direction::Left | Direction::Up => ratio.saturating_sub(500),
        };
        let next = next.clamp(1000, 9000);
        if self.workspace.layout_mut().set_split_ratio(split, next) {
            self.checkpoint_layout();
            cx.notify();
        }
    }

    fn begin_split_drag(
        &mut self,
        split: u64,
        axis: SplitAxis,
        origin: Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let ratio = self
            .workspace
            .layout()
            .active_tab()
            .and_then(|tab| split_ratio(tab.root(), split))
            .unwrap_or(5000);
        let span = self
            .split_spans
            .borrow()
            .get(&split)
            .copied()
            .unwrap_or(500.0)
            .max(120.0);
        self.split_drag = Some(SplitDrag {
            split,
            axis,
            origin,
            origin_ratio: ratio,
            span,
        });
        cx.notify();
    }

    fn split_drag_canvas(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Canvas<gpui::Bounds<gpui::Pixels>> {
        let view = cx.entity().downgrade();
        gpui::canvas(
            |bounds, _window, _app| bounds,
            move |_bounds, _prepaint, window, _app| {
                let view_move = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, app| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let _ = view_move.update(app, |this, cx| {
                        this.drag_split(event.position, cx);
                    });
                });
                let view_up = view.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, app| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    let _ = view_up.update(app, |this, cx| {
                        if this.split_drag.take().is_some() {
                            this.checkpoint_layout();
                            cx.notify();
                        }
                    });
                });
            },
        )
    }

    fn drag_split(&mut self, position: Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.split_drag else {
            return;
        };
        let delta = match drag.axis {
            SplitAxis::LeftRight => f32::from(position.x) - f32::from(drag.origin.x),
            SplitAxis::TopBottom => f32::from(position.y) - f32::from(drag.origin.y),
        };
        let ratio_delta = ((delta / drag.span.max(120.0)) * 10_000.0).round() as i32;
        let next = (i32::from(drag.origin_ratio) + ratio_delta).clamp(1000, 9000) as u16;
        if self
            .workspace
            .layout_mut()
            .set_split_ratio(drag.split, next)
        {
            cx.notify();
        }
    }

    fn leaf_view(
        &self,
        leaf: &crate::app::layout::Leaf,
        _active_tree: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let pane = leaf.id();
        let active = self.workspace.layout().active_pane() == Some(pane);
        let session = leaf.session();
        // A tab with one pane needs no pane chrome: the session bar already names
        // it and carries the split buttons, and a focus frame around the only pane
        // marks nothing.
        // A waiting pane is no exception: its card names the wait and carries its own
        // remove, so a lone one is not framed as "Pane 1 · Active" over nothing.
        let solo = self.active_tab_is_solo();
        let mut frame = div()
            .id(SharedString::from(format!("pane.leaf.{pane}")))
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .when(!solo, |frame| {
                // Crisp 1px split frame with accent highlight on active pane (R4).
                frame
                    .rounded(self.metrics().radius_small())
                    .border_1()
                    .border_color(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
            })
            .when(active, |frame| {
                frame.debug_selector(|| "pane.active".to_owned())
            })
            .when(!active, |frame| {
                frame
                    .debug_selector(|| "pane.idle".to_owned())
                    .capture_any_mouse_down(cx.listener(
                        move |this, event: &MouseDownEvent, window, cx| {
                            if matches!(event.button, MouseButton::Middle | MouseButton::Right)
                                && this.workspace.layout_mut().focus_pane(pane)
                            {
                                this.present_active_pane(window, cx);
                            }
                        },
                    ))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    this.focus_leaf(pane, window, cx);
                }),
            );
        if !solo && !self.focus_mode {
            frame = frame.child(self.leaf_header(leaf, active, cx));
        }
        // Focus mode hides the pane heads, not the broadcast: a member still says so,
        // in a mark over its corner, so keys are never sent to several sessions with
        // nothing on screen to show it (R1). A terminal lays the mark over its grid,
        // under its banner; a pane with no terminal carries it over its own corner.
        let mut corner_mark = if self.focus_mode {
            session.and_then(|id| self.broadcast_corner_mark(id, active, cx))
        } else {
            None
        };
        if leaf.is_pending() {
            frame = frame.child(self.pending_card(leaf, cx));
        } else if let Some(id) = session
            && let Some(surface) = self.desktop_for(id)
        {
            // A desktop pane draws its own canvas and its own status card.
            frame = frame.child(surface.clone());
        } else if let Some(id) = session
            && let Some(terminal) = self.pane_for(id)
        {
            terminal.read(cx).set_focus_mode(self.focus_mode);
            terminal.read(cx).set_workbench_bar_managed(true);
            // Every visible split pane states why its session ended in a banner above
            // the grid it ended on, including background panes before activation (ADR-6).
            self.hand_banner(id, terminal, cx);
            if let Some(mark) = corner_mark.take() {
                terminal.read(cx).set_corner_mark(mark.into_any_element());
            }
            frame = frame.child(terminal.clone());
        } else if let Some(id) = session
            && let Some(screen) = self.reconnect_screen(id).cloned()
        {
            // A remote session that is reconnecting keeps its last screen under the
            // banner that says so, until the new terminal takes its place (ADR-6).
            screen.read(cx).set_focus_mode(self.focus_mode);
            screen.read(cx).set_workbench_bar_managed(true);
            self.hand_banner(id, &screen, cx);
            if let Some(mark) = corner_mark.take() {
                screen.read(cx).set_corner_mark(mark.into_any_element());
            }
            frame = frame.child(screen);
        } else if let Some(id) = session {
            // No terminal to lay a card over: the card takes the pane's place, centred,
            // on the terminal's own floor.
            let card = self
                .active_failure_notice(Some(id), cx)
                .or_else(|| self.session_state_card(id, cx));
            frame = frame.child(self.status_card_floor(
                SharedString::from(format!("pane.state.{pane}")),
                card.map(|card| self.entering_status_card(id, card)),
            ));
        }
        if let Some(mark) = corner_mark {
            frame = frame.relative().child(mark);
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(frame)
    }

    /// What marks one pane of a split tab (R12).
    ///
    /// It is not a second session bar. The tab already carries the session's name, its
    /// colour and its state; repeating them in every pane is what the merge removed, and
    /// two panes of one session would then write the same sentence twice. A pane is
    /// marked by its slot - "Pane 1", "Pane 2" - and the active one takes the accent, so
    /// where the keys are is still visible. The pane's own close and zoom stay on it:
    /// they belong to that pane, not to the session.
    /// Returns (and lazily creates) the keyboard focus handle for a split divider at any
    /// nesting depth.
    fn divider_focus_handle(&self, id: u64, cx: &mut Context<Self>) -> gpui::FocusHandle {
        self.divider_focuses
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// Resolves a pane leaf's display name, optional secondary target/address, full tooltip,
    /// and connection status tone from either its live session or its pending target.
    pub(super) fn leaf_identity(
        &self,
        leaf: &crate::app::layout::Leaf,
    ) -> (String, Option<String>, String, Option<Tone>) {
        let strings = self.strings();
        let locale = self.workspace.locale();
        if let Some(session_id) = leaf.session()
            && let Some(session) = self.workspace.session(session_id)
        {
            let name = session.title().to_owned();
            let target = match session.kind() {
                shellune_core::SessionKind::Local { .. } => {
                    super::program_label(&super::session_target(&self.book, session))
                }
                _ => self.target_of(session),
            };
            let state = self.session_display_state(session, locale);
            let detail = (!target.is_empty() && target != name).then_some(target);
            let tooltip = match &detail {
                Some(detail) => format!("{name} · {detail} · {state}"),
                None => format!("{name} · {state}"),
            };
            return (
                name,
                detail,
                tooltip,
                Some(super::session_tone(session.state())),
            );
        }
        let (name, detail) = match leaf.target() {
            target @ PaneTarget::Local { shell, .. } => {
                let name = self
                    .shell_for_local_leaf(leaf.id(), target)
                    .map(|found| found.name().to_owned())
                    .or_else(|| shell.as_deref().map(super::program_label))
                    .unwrap_or_else(|| strings.session_kind_local.to_owned());
                (name, None)
            }
            PaneTarget::Remote { host } => match self.book.host(*host) {
                Some(saved) => (saved.name().to_owned(), Some(saved.target())),
                None => (strings.pane_missing_host.to_owned(), None),
            },
            PaneTarget::Rdp { host }
            | PaneTarget::Vnc { host }
            | PaneTarget::Serial { host }
            | PaneTarget::Telnet { host } => match self.book.connection(*host) {
                Some(record) => (record.name().to_owned(), Some(record.target())),
                None => (strings.pane_missing_host.to_owned(), None),
            },
        };
        let state = if leaf.mark().is_some() {
            strings.pane_missing_host
        } else {
            strings.pane_pending
        };
        let tooltip = match &detail {
            Some(detail) if detail != &name => format!("{name} · {detail} · {state}"),
            _ => format!("{name} · {state}"),
        };
        let tone = if leaf.mark().is_some() {
            Tone::Warning
        } else {
            Tone::Neutral
        };
        (name, detail, tooltip, Some(tone))
    }

    fn leaf_header(
        &self,
        leaf: &crate::app::layout::Leaf,
        active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let pane = leaf.id();
        let slot = self.pane_slot(pane);
        let (identity, _detail, identity_tooltip, status_tone) = self.leaf_identity(leaf);
        // A pane whose program titled its window shows that title, and its tooltip
        // still says what the pane really is (R2). Everything else that names a pane
        // - the broadcast picker, a pending card - keeps the session's own name.
        let program = leaf
            .session()
            .and_then(|id| self.workspace.program_title(id))
            .map(str::to_owned);
        let identity_tooltip = match &program {
            Some(program) => format!("{program} · {identity_tooltip}"),
            None => identity_tooltip,
        };
        let identity = program.unwrap_or(identity);
        let heading_label = if identity.is_empty() {
            match slot {
                Some(slot) => format!("{} {slot}", strings.pane_label),
                None => strings.pane_label.to_owned(),
            }
        } else {
            identity
        };
        let zoomed = self
            .workspace
            .layout()
            .active_tab()
            .is_some_and(|tab| tab.zoomed() == Some(pane));
        let broadcast_badge = leaf
            .session()
            .and_then(|session| self.broadcast_badge(session, active, cx));
        let show_detach_in_head = broadcast_badge.is_none();
        let inactive_hovered = !active && self.hovered_pane_head == Some(pane);
        // Reserve room for zoom and close. Clip the title and badge first.
        div()
            .id(SharedString::from(format!("pane.head.{pane}")))
            .debug_selector(move || format!("pane.head.{pane}"))
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .h(metrics.hit_target().max(metrics.space(PANE_HEAD_HEIGHT)))
            .px(metrics.space(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            // The active pane is marked by its own fill and an accent bar, not only by
            // the weight of a word: the frame around it is the other half of the mark.
            .when(active, |row| row.bg(theme::swatch(palette::SURFACE)))
            .when(!active, |row| row.bg(theme::swatch(palette::CANVAS)))
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered && this.hovered_pane_head != Some(pane) {
                    this.hovered_pane_head = Some(pane);
                    cx.notify();
                } else if !*hovered && this.hovered_pane_head == Some(pane) {
                    this.hovered_pane_head = None;
                    cx.notify();
                }
            }))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() >= 2 {
                        cx.stop_propagation();
                        this.zoom_pane(pane, window, cx);
                    }
                }),
            )
            .child(
                crate::app::components::accent_mark(active, metrics).when(active, |mark| {
                    mark.debug_selector(|| "pane.active.mark".to_owned())
                }),
            )
            .children(status_tone.map(|tone| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .debug_selector(move || format!("pane.status.{pane}"))
                    .child(crate::app::components::status_dot(tone, metrics))
            }))
            // The name and the "Zoomed" chip give way before a broadcast mark, so the
            // count the pane with the keys shows is never the part cut (R1).
            .child(super::broadcast::yields_to_broadcast(
                div()
                    .id(SharedString::from(format!("pane.slot.{pane}")))
                    .flex_shrink()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .when(active, |label| {
                        label
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .when(!active, |label| {
                        label.text_color(theme::swatch(palette::TEXT_MUTED))
                    })
                    .debug_selector(move || format!("pane.slot.{pane}"))
                    .tooltip(crate::app::components::tooltip(SharedString::from(
                        identity_tooltip,
                    )))
                    .child(SharedString::from(heading_label)),
            ))
            // Which pane holds the keys is said by the accent frame round it, the bar at
            // the head's start and the head's raised fill, not by a word beside its name
            // (R3). A zoomed pane says so in words: the other panes are hidden behind it,
            // which no frame shows.
            .when(zoomed, |row| {
                row.child(super::broadcast::yields_to_broadcast(
                    crate::app::components::chip_within(
                        crate::app::copy::ux().pane_zoomed,
                        Tone::Accent,
                        metrics,
                    )
                    .debug_selector(|| "pane.zoomed".to_owned()),
                ))
            })
            // A pane in its tab's broadcast group says so on its head, in words and an
            // icon; the pane the keys are in says how many panes its input reaches (R1).
            .children(broadcast_badge)
            .child(div().flex_1())
            .when(active, |row| {
                let zoom_base = if zoomed {
                    strings.pane_unzoom
                } else {
                    strings.pane_zoom
                };
                let zoom_tip = match self.keymap.label("pane.zoom") {
                    Some(shortcut) => format!("{zoom_base} ({shortcut})"),
                    None => zoom_base.to_owned(),
                };
                let zoom_btn = crate::app::components::toggle_icon_button(
                    if zoomed { Icon::Restore } else { Icon::Zoom },
                    zoomed,
                    metrics,
                )
                .flex_none()
                .w(metrics.hit_target())
                .h(metrics.hit_target())
                .id(SharedString::from(format!("pane.zoom.{pane}")))
                .debug_selector(|| "pane.zoom".to_owned())
                .tooltip(crate::app::components::tooltip(SharedString::from(
                    zoom_tip,
                )))
                .on_click(cx.listener(|this, _event, window, cx| {
                    cx.stop_propagation();
                    this.toggle_active_zoom(window, cx);
                }));
                let close_tip = match self.keymap.label("tab.close") {
                    Some(shortcut) => format!("{} ({shortcut})", strings.pane_close),
                    None => strings.pane_close.to_owned(),
                };
                let detach_tip = crate::app::copy::ux().pane_detach_to_tab;
                row.child(zoom_btn)
                    .when(show_detach_in_head, |row| {
                        row.child(self.pane_icon(
                            pane,
                            "detach",
                            Icon::PopOut,
                            detach_tip,
                            cx,
                            move |this, window, cx| {
                                this.detach_pane_to_tab(pane, window, cx);
                            },
                        ))
                    })
                    .child(self.pane_icon(
                        pane,
                        "close",
                        Icon::Close,
                        close_tip,
                        cx,
                        move |this, _window, cx| this.close_one_pane(pane, cx),
                    ))
            })
            .when(inactive_hovered, |row| {
                let zoom_tip = match self.keymap.label("pane.zoom") {
                    Some(shortcut) => format!("{} ({shortcut})", strings.pane_zoom),
                    None => strings.pane_zoom.to_owned(),
                };
                let detach_tip = crate::app::copy::ux().pane_detach_to_tab;
                row.child(
                    crate::app::components::icon_only_button(Icon::Zoom, metrics)
                        .flex_none()
                        .w(metrics.hit_target())
                        .h(metrics.hit_target())
                        .id(SharedString::from(format!("pane.zoom.{pane}")))
                        .debug_selector(move || format!("pane.zoom.{pane}"))
                        .tooltip(crate::app::components::tooltip(SharedString::from(
                            zoom_tip,
                        )))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
                        )
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.zoom_pane(pane, window, cx);
                        })),
                )
                .when(show_detach_in_head, |row| {
                    row.child(
                        crate::app::components::icon_only_button(Icon::PopOut, metrics)
                            .flex_none()
                            .w(metrics.hit_target())
                            .h(metrics.hit_target())
                            .id(SharedString::from(format!("pane.detach.{pane}")))
                            .debug_selector(move || format!("pane.detach.{pane}"))
                            .tooltip(crate::app::components::tooltip(detach_tip))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
                            )
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.detach_pane_to_tab(pane, window, cx);
                            })),
                    )
                })
                .child(
                    crate::app::components::icon_only_button(Icon::Close, metrics)
                        .flex_none()
                        .w(metrics.hit_target())
                        .h(metrics.hit_target())
                        .id(SharedString::from(format!("pane.close.{pane}")))
                        .debug_selector(move || format!("pane.close.{pane}"))
                        .tooltip(crate::app::components::tooltip(strings.pane_close))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
                        )
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.close_one_pane(pane, cx);
                        })),
                )
            })
    }

    /// Where one pane sits in its tab, counting from one, as the pane mark writes it.
    fn pane_slot(&self, pane: PaneId) -> Option<usize> {
        let tab = self.workspace.layout().active_tab()?;
        let mut leaves = Vec::new();
        collect_leaves(tab.root(), &mut leaves);
        leaves
            .iter()
            .position(|leaf| leaf.id() == pane)
            .map(|index| index + 1)
    }

    /// Whether the active tab holds exactly one pane and shows it unzoomed.
    pub(super) fn active_tab_is_solo(&self) -> bool {
        self.workspace
            .layout()
            .active_tab()
            .is_some_and(|tab| matches!(tab.root(), Node::Leaf(_)) && tab.zoomed().is_none())
    }

    fn pane_icon(
        &self,
        pane: PaneId,
        name: &'static str,
        icon: Icon,
        label: impl Into<SharedString> + 'static,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let metrics = self.metrics();
        let selector = format!("pane.{name}");
        crate::app::components::icon_only_button(icon, metrics)
            // The pane header is 28px tall; the button keeps the 24x24 minimum so a
            // reduced text size cannot shrink the target (R4).
            .flex_none()
            .w(metrics.hit_target())
            .h(metrics.hit_target())
            .id(SharedString::from(format!("pane.{name}.{pane}")))
            .debug_selector(move || selector.clone())
            .tooltip(crate::app::components::tooltip(label))
            .on_click(cx.listener(move |this, _event, window, cx| {
                cx.stop_propagation();
                click(this, window, cx);
            }))
    }

    fn pending_card(&self, leaf: &crate::app::layout::Leaf, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let pane = leaf.id();
        let missing = leaf.mark().is_some();
        let (target_name, target_detail, _tooltip, _tone) = self.leaf_identity(leaf);
        let target_summary = match target_detail {
            Some(detail) if detail != target_name => format!("{target_name} · {detail}"),
            _ => target_name,
        };
        let mode = match leaf.mode() {
            TerminalMode::Classic => strings.pane_mode_classic,
            TerminalMode::Integrated => strings.pane_mode_integrated,
        };
        let mut card = div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(metrics.space(spacing::TIGHT))
            .p(metrics.space(spacing::SNUG))
            .debug_selector(|| "pane.pending".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(metrics.scale(PENDING_EMBLEM_SIZE))
                    .mb(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .child(crate::app::icons::icon(
                        Icon::Terminal,
                        metrics.icon_size(),
                        theme::swatch(palette::ACCENT_ON_TINT),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.title_size())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.pane_pending),
                    )
                    .child(crate::app::components::tag(mode, metrics)),
            )
            .when(!missing && !target_summary.is_empty(), |card| {
                card.child(
                    div()
                        .max_w(metrics.scale(PENDING_WORDS_MAX_WIDTH))
                        .truncate()
                        .text_size(metrics.label_size())
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(move || format!("pane.pending.target.{pane}"))
                        .child(SharedString::from(target_summary)),
                )
            })
            .child(
                div()
                    .max_w(metrics.scale(PENDING_WORDS_MAX_WIDTH))
                    .mb(metrics.space(spacing::HAIRLINE))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .text_center()
                    .child(strings.pane_pending_body),
            );
        if missing {
            card = card
                .debug_selector(|| "pane.missing".to_owned())
                .child(self.notice_line(
                    format!(
                        "{} {}",
                        strings.pane_missing_host, strings.pane_missing_next
                    ),
                    Tone::Warning,
                ));
        }
        card.child(
            div()
                .flex()
                .gap(metrics.space(spacing::TIGHT))
                .when(!missing, |row| {
                    // The click hands over its window, so a local shell that starts
                    // here takes the keyboard at once, as one started anywhere else
                    // does; a remote pane only opens its form.
                    row.child(
                        crate::app::components::compact_button(
                            strings.pane_connect,
                            Variant::Primary,
                            metrics,
                        )
                        .id(SharedString::from(format!("pane.connect.{pane}")))
                        .debug_selector(move || format!("pane.connect.{pane}"))
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.connect_leaf(pane, Some(window), cx);
                            },
                        )),
                    )
                })
                .when(!missing && self.waiting_local_panes().len() > 1, |row| {
                    row.child(
                        crate::app::components::compact_button(
                            strings.pane_connect_all,
                            Variant::Ghost,
                            metrics,
                        )
                        .id(SharedString::from(format!("pane.connect_all.{pane}")))
                        .debug_selector(|| "pane.connect_all".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.connect_waiting_local_panes(window, cx);
                            },
                        )),
                    )
                })
                .child(self.text_button(
                    SharedString::from(format!("pane.remove.{pane}")),
                    strings.pane_remove,
                    Variant::Ghost,
                    cx,
                    move |this, cx| this.close_one_pane(pane, cx),
                )),
        )
    }

    /// A tab that is only waiting, drawn in the same strip and the same shape as the
    /// tabs of live sessions (R2).
    ///
    /// Its dot is the neutral "not started" mark and its word is in the tooltip, so a
    /// restored strip of waiting tabs is as narrow as one of running ones.
    pub(super) fn pending_tab(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let tab = self.workspace.layout().tabs().get(index);
        let tab_id = tab.map(|tab| tab.id());
        let locked = tab.is_some_and(|tab| tab.locked());
        let title = self.pending_tab_title(index);
        let accent = tab.and_then(|tab| tab.accent());
        let selected = self.tab_is_current(index);
        let tooltip = format!("{title} · {}", strings.pane_pending);
        let title_width = super::tab_title_width(window, &title, metrics);
        let (panes, panes_room) = self.tab_panes_badge(index, window);
        let lock_room = if locked {
            metrics.scale(super::TAB_LOCK_ICON + super::TAB_BODY_GAP)
        } else {
            px(0.0)
        };
        let focus = tab_id.map(|tab| self.tab_focus_handle(tab, cx));
        let keyboard_on = focus.as_ref().is_some_and(|focus| focus.is_focused(window));
        let frame = super::browser_tab(
            ("session.tab", index),
            format!("session.tab.{index}"),
            selected,
            accent.map(|accent| (accent, format!("session.tab.accent.{index}"))),
            metrics,
        )
        // As wide as its title, within the strip's bounds, as a session tab (R2).
        .max_w(metrics.tab_max_width())
        .flex_shrink()
        .min_w(
            (self.tab_min_width(title_width, false) + panes_room + lock_room)
                .min(metrics.tab_max_width()),
        )
        .when_some(focus, |frame, focus| frame.track_focus(&focus))
        // A waiting tab the keyboard is on wears the same focus ring as a live one:
        // the current tab shows its close button anyway (R2).
        .when(keyboard_on, |frame| {
            super::tab_focus_ring(frame, index, metrics)
        })
        .on_key_down(
            cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                this.tab_key(index, event, window, cx);
            }),
        )
        // As a session tab, the pointer does not put the keyboard on the tab.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_this, _event, window, _cx| window.prevent_default()),
        )
        .tooltip(crate::app::components::tooltip(tooltip))
        .on_click(
            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                this.select_tab(index, window, cx);
                if event.click_count() == 2 {
                    let tab = this.workspace.layout().tabs().get(index).map(|t| t.id());
                    this.handle_tab_double_click(tab, None, window, cx);
                }
            }),
        )
        .when_some(tab_id, |frame, tab_id| {
            frame.on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                this.tab_hover_changed(tab_id, *hovered, window, cx);
            }))
        })
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.close_pending_tab(index, cx);
            }),
        )
        .when_some(tab_id, |frame, tab_id| {
            frame.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_pending_tab_menu(tab_id, event, window, cx);
                }),
            )
        });
        let body = super::tab_body(metrics)
            .child(crate::app::components::pulsing_status_dot(
                Tone::Neutral,
                metrics,
                false,
                ("session.tab.pulse", index),
                format!("session.tab.dot.{index}"),
            ))
            .when(locked, |body| {
                body.child(
                    div()
                        .id(SharedString::from(format!("session.tab.lock.{index}")))
                        .debug_selector(move || format!("session.tab.lock.{index}"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .tooltip(crate::app::components::tooltip(
                            crate::app::copy::tabs_panes_ux::tabs_panes_ux_for(
                                self.workspace.locale(),
                            )
                            .tab_locked_tip,
                        ))
                        .child(crate::app::icons::icon(
                            crate::app::icons::Icon::Lock,
                            metrics.scale(super::TAB_LOCK_ICON),
                            theme::swatch(palette::ACCENT),
                        )),
                )
            })
            .child(super::tab_title_label(
                title,
                None,
                title_width,
                selected,
                format!("session.tab.title.{index}"),
                metrics,
            ))
            .children(panes);
        frame.child(body).child(
            super::tab_close_button(
                ("session.tab.close", index),
                format!("session.tab.close.{index}"),
                format!("session.tab.{index}"),
                selected || keyboard_on,
                metrics,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.close_pending_tab(index, cx);
            })),
        )
    }

    /// The title of the waiting tab at `index`: the user's name for it, else its
    /// automatic one. A waiting split tab is named as a live one is, without a "+N":
    /// how many panes it holds is the count beside its title (R2).
    fn pending_tab_title(&self, index: usize) -> String {
        self.workspace
            .layout()
            .tabs()
            .get(index)
            .map(|tab| tab.display_title().to_owned())
            .unwrap_or_else(|| self.strings().pane_pending.to_owned())
    }

    /// The count a split tab carries beside its title, and the room it takes there (R2).
    ///
    /// The title names the pane the keys are in; the count says how many panes the tab
    /// holds, beside the split icon, and its tooltip names every one of them in tree
    /// order. A tab of one pane carries nothing and takes no room.
    pub(super) fn tab_panes_badge(
        &self,
        index: usize,
        window: &Window,
    ) -> (Option<gpui::Stateful<gpui::Div>>, Pixels) {
        let Some(tab) = self.workspace.layout().tabs().get(index) else {
            return (None, px(0.0));
        };
        let mut leaves = Vec::new();
        collect_leaves(tab.root(), &mut leaves);
        let count = leaves.len();
        if count < 2 {
            return (None, px(0.0));
        }
        let metrics = self.metrics();
        let ux = crate::app::copy::tabs_panes_ux::tabs_panes_ux_for(self.workspace.locale());
        let names: Vec<String> = leaves
            .iter()
            .map(|leaf| {
                let name = self.leaf_identity(leaf).0;
                if name.is_empty() {
                    self.strings().pane_label.to_owned()
                } else {
                    name
                }
            })
            .collect();
        let tooltip = ux
            .tab_panes_tip
            .replace("{count}", &count.to_string())
            .replace("{names}", &names.join(ux.tab_panes_separator));
        let digits = count.to_string();
        let digits_width = {
            let style = window.text_style();
            let run = style.to_run(digits.len());
            window
                .text_system()
                .layout_line(&digits, metrics.caption_size(), &[run], None)
                .width
                .ceil()
        };
        let icon = metrics.scale(TAB_PANES_ICON);
        let pad = metrics.space(spacing::HALF + 1.0);
        let gap = metrics.space(spacing::HALF);
        let room = icon + gap + digits_width + pad * 2.0 + metrics.scale(super::TAB_BODY_GAP);
        let badge = div()
            .id(("session.tab.panes", index))
            .debug_selector(move || format!("session.tab.{index}.panes"))
            .flex()
            .flex_none()
            .items_center()
            .gap(gap)
            .h(metrics.scale(TAB_PANES_HEIGHT))
            .px(pad)
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::SURFACE_SELECTED))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(crate::app::icons::icon(
                Icon::SplitRight,
                icon,
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(SharedString::from(digits))
            .tooltip(crate::app::components::tooltip(tooltip));
        (Some(badge), room)
    }

    pub(super) fn close_pending_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_tab_indexes(cx, |candidate| candidate == index);
    }

    fn focus_leaf(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.layout_mut().focus_pane(pane) {
            self.present_active_pane(window, cx);
        }
    }

    fn close_one_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let session = self
            .workspace
            .layout()
            .leaves()
            .into_iter()
            .find(|leaf| leaf.id() == pane)
            .and_then(|leaf| leaf.session());
        if let Some(id) = session {
            self.request_close_session(id, cx);
            return;
        }
        if self.workspace.layout_mut().close_pane(pane) {
            self.sync_layout_focus(cx);
            self.checkpoint_layout();
        }
    }

    /// Starts the pane the user pointed at. A missing host is not dialed.
    pub(super) fn connect_leaf(
        &mut self,
        pane: PaneId,
        _window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(leaf) = self
            .workspace
            .layout()
            .leaves()
            .into_iter()
            .find(|leaf| leaf.id() == pane)
            .cloned()
        else {
            return;
        };
        if leaf.mark().is_some() {
            return;
        }
        match leaf.target().clone() {
            target @ PaneTarget::Local { .. } => {
                let Some(shell) = self.shell_for_local_leaf(pane, &target) else {
                    return;
                };
                self.workspace.arm_adopt(pane);
                self.start_shell(shell, cx);
            }
            PaneTarget::Remote { host } => {
                let Some(host) = self.book.host(host).cloned() else {
                    cx.notify();
                    return;
                };
                self.park_focused_form();
                self.workspace.arm_adopt(pane);
                self.open_remote_after_park(&host, cx);
            }
            // A desktop pane starts its own protocol worker, one session per pane
            // (R18, R19), and a serial pane opens its own device (R21). Neither is
            // dialled before the user points at it, which is why a restored layout
            // places these panes as waiting ones.
            PaneTarget::Rdp { host } => {
                self.open_desktop_leaf(pane, host, shellune_core::ProtocolKind::Rdp, cx);
            }
            PaneTarget::Vnc { host } => {
                self.open_desktop_leaf(pane, host, shellune_core::ProtocolKind::Vnc, cx);
            }
            PaneTarget::Serial { host } => {
                self.open_serial_leaf(pane, host, cx);
            }
            // A Telnet pane dials its own connection, one session per pane (R6).
            PaneTarget::Telnet { host } => {
                self.open_telnet_leaf(pane, host, cx);
            }
        }
    }

    /// The waiting panes of the active tab that a click can start on its own: local
    /// shells whose target is still known. A remote pane asks for its sign-in first.
    fn waiting_local_panes(&self) -> Vec<PaneId> {
        let Some(tab) = self.workspace.layout().active_tab() else {
            return Vec::new();
        };
        let mut leaves = Vec::new();
        collect_leaves(tab.root(), &mut leaves);
        leaves
            .into_iter()
            .filter(|leaf| {
                leaf.is_pending()
                    && leaf.mark().is_none()
                    && matches!(leaf.target(), PaneTarget::Local { .. })
            })
            .map(|leaf| leaf.id())
            .collect()
    }

    /// Starts every waiting local pane of the active tab and leaves the keyboard in the
    /// active pane, or in the last one started.
    fn connect_waiting_local_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut panes = self.waiting_local_panes();
        let active = self.workspace.layout().active_pane();
        if let Some(index) = active.and_then(|active| panes.iter().position(|p| *p == active)) {
            let active = panes.remove(index);
            panes.push(active);
        }
        let last = panes.len().saturating_sub(1);
        for (index, pane) in panes.into_iter().enumerate() {
            if index == last {
                self.connect_leaf(pane, Some(&mut *window), cx);
            } else {
                self.connect_leaf(pane, None, cx);
            }
        }
        cx.notify();
    }
}

fn window_is_blank(window: &shellune_core::RestoredWindow) -> bool {
    window.tabs().is_empty() && window.active_tab().is_none() && !window.panel().visible()
}

#[cfg(test)]
fn leaf_sessions(node: &Node) -> Vec<Option<SessionId>> {
    match node {
        Node::Leaf(leaf) => vec![leaf.session()],
        Node::Split { first, second, .. } => {
            let mut ids = leaf_sessions(first);
            ids.extend(leaf_sessions(second));
            ids
        }
    }
}

fn sessions_in_node(node: &Node) -> Vec<SessionId> {
    match node {
        Node::Leaf(leaf) => leaf.session().into_iter().collect(),
        Node::Split { first, second, .. } => {
            let mut ids = sessions_in_node(first);
            ids.extend(sessions_in_node(second));
            ids
        }
    }
}

fn node_has_pending(node: &Node) -> bool {
    match node {
        Node::Leaf(leaf) => leaf.is_pending(),
        Node::Split { first, second, .. } => node_has_pending(first) || node_has_pending(second),
    }
}

fn collect_leaves<'a>(node: &'a Node, out: &mut Vec<&'a crate::app::layout::Leaf>) {
    match node {
        Node::Leaf(leaf) => out.push(leaf),
        Node::Split { first, second, .. } => {
            collect_leaves(first, out);
            collect_leaves(second, out);
        }
    }
}

fn find_node(node: &Node, pane: PaneId) -> Option<&Node> {
    match node {
        Node::Leaf(leaf) if leaf.id() == pane => Some(node),
        Node::Leaf(_) => None,
        Node::Split { first, second, .. } => {
            find_node(first, pane).or_else(|| find_node(second, pane))
        }
    }
}

fn all_split_ids(node: &Node) -> Vec<u64> {
    let mut ids = Vec::new();
    fn collect(node: &Node, out: &mut Vec<u64>) {
        if let Some((id, _, _, first, second)) = node.split() {
            out.push(id);
            collect(first, out);
            collect(second, out);
        }
    }
    collect(node, &mut ids);
    ids
}

fn split_ratio(node: &Node, split: u64) -> Option<u16> {
    let (id, _, ratio, first, second) = node.split()?;
    if id == split {
        return Some(ratio);
    }
    split_ratio(first, split).or_else(|| split_ratio(second, split))
}

#[cfg(test)]
impl ShelluneView {
    pub fn split_active_for_test(
        &mut self,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split_active(axis, window, cx);
    }

    pub fn focus_direction_for_test(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_direction(direction, window, cx);
    }

    pub fn resize_direction_for_test(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resize_direction(direction, window, cx);
    }

    pub fn layout_ratios_for_test(&self) -> Vec<(SplitAxis, u16)> {
        self.workspace.layout().active_ratios()
    }

    pub fn active_leaf_sessions_for_test(&self) -> Vec<Option<SessionId>> {
        self.workspace
            .layout()
            .active_tab()
            .map(|tab| leaf_sessions(tab.root()))
            .unwrap_or_default()
    }

    pub fn pending_pane_count_for_test(&self) -> usize {
        self.workspace
            .layout()
            .leaves()
            .iter()
            .filter(|leaf| leaf.is_pending())
            .count()
    }

    pub fn missing_host_panes_for_test(&self) -> Vec<shellune_core::HostId> {
        self.workspace
            .layout()
            .leaves()
            .iter()
            .filter_map(|leaf| {
                leaf.mark()
                    .map(|crate::app::layout::LeafMark::MissingHost { host }| *host)
            })
            .collect()
    }

    pub fn layout_notice_count_for_test(&self) -> usize {
        self.workspace.layout().notices().len()
    }

    pub fn layout_error_for_test(&self) -> Option<&str> {
        self.layout_error.as_deref()
    }

    pub fn split_pending_for_test(
        &mut self,
        axis: SplitAxis,
        target: PaneTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let id = self.workspace.layout_mut().split_pending(axis, target)?;
        self.present_active_pane(window, cx);
        self.checkpoint_layout();
        Some(id)
    }

    pub fn close_pending_for_test(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pane) = self
            .workspace
            .layout()
            .leaves()
            .iter()
            .find(|leaf| leaf.is_pending())
            .map(|leaf| leaf.id())
        else {
            return false;
        };
        self.close_one_pane(pane, cx);
        true
    }
}

impl ShelluneView {
    /// Include terminal leaves in visual order, including the siblings of a
    /// zoomed split. Never turn pending connections into active sessions.
    pub(crate) fn search_sources(
        &self,
        cx: &gpui::App,
    ) -> Vec<crate::app::terminal::window_search::SearchSource> {
        use crate::app::terminal::window_search::SearchSource;
        let mut sources = Vec::new();
        for (tab_index, tab) in self.workspace.layout().tabs().iter().enumerate() {
            let mut leaves = Vec::new();
            collect_leaves(tab.root(), &mut leaves);
            for (index, leaf) in leaves.into_iter().enumerate() {
                let Some(pane) = leaf.session().and_then(|id| self.pane_for(id)) else {
                    continue;
                };
                let terminal = pane.read(cx);
                if terminal.can_search() {
                    let mut label =
                        format!("{}.{} · {}", tab_index + 1, index + 1, tab.display_title());
                    let target = terminal.connected_target();
                    if !target.is_empty() && target != tab.display_title() {
                        label.push_str(" · ");
                        label.push_str(&target);
                    }
                    sources.push(SearchSource {
                        pane: pane.downgrade(),
                        tag: terminal.tag(),
                        label,
                    });
                }
            }
        }
        sources
    }

    pub(crate) fn contains_search_source(
        &self,
        source: &crate::app::terminal::window_search::SearchSource,
        cx: &gpui::App,
    ) -> bool {
        self.pane_for(source.tag.session).is_some_and(|pane| {
            let terminal = pane.read(cx);
            pane.entity_id() == source.pane.entity_id()
                && terminal.tag() == source.tag
                && terminal.can_search()
        })
    }

    pub(crate) fn activate_search_source(
        &mut self,
        source: &crate::app::terminal::window_search::SearchSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = source.tag.session;
        if !self.contains_search_source(source, cx) {
            return false;
        }
        let Some((pane_id, hidden)) = self.workspace.layout().tabs().iter().find_map(|tab| {
            let mut leaves = Vec::new();
            collect_leaves(tab.root(), &mut leaves);
            leaves
                .into_iter()
                .find(|leaf| leaf.session() == Some(id))
                .map(|leaf| {
                    (
                        leaf.id(),
                        tab.zoomed().is_some_and(|zoomed| zoomed != leaf.id()),
                    )
                })
        }) else {
            return false;
        };
        self.activate_in(id, window, cx);
        if self.active != Some(id) || !self.workspace.layout_mut().focus_pane(pane_id) {
            return false;
        }
        // focus_pane transfers zoom. Restore the hidden pane's split width so
        // reflow cannot move the selected match to a different column.
        if hidden {
            self.workspace.layout_mut().toggle_zoom();
        }
        true
    }
}
