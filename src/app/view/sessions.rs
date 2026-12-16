//! Managing the session records listed on the local shells and sessions pages.
//!
//! A tab that is closed leaves its session behind as a record ("closed"), so the list
//! says what ran. Without a way to act on those records the list only grows; this is
//! where a record is opened, reopened, closed or removed, from the row's own buttons
//! or from its context menu, and where every closed record is cleared at once.

use gpui::prelude::*;
use gpui::{Context, Div, MouseButton, Pixels, Point, SharedString, Window, div, px};
use shellune_core::{
    HostId, PaneId, Session, SessionId, SessionKind, SessionState, SplitAxis, TabId,
};

use super::ShelluneView;
use super::overlays::clamp_menu;
use super::shell::BarControl;
use crate::app::components;
use crate::app::copy::menus_redesign_ux::menus_redesign_ux_for;
use crate::app::icons::Icon;
use crate::app::theme::{self, palette, spacing};

// The menu pieces are the shared components: a session row's menu is the same object as
// every other context menu.
use crate::app::components::{menu_card, menu_divider, menu_entry};

/// The width a session row's menu is kept inside the window by, before zoom.
const SESSION_MENU_WIDTH: f32 = 210.0;

/// The width a split's menu is kept inside the window by, before zoom.
const SPLIT_MENU_WIDTH: f32 = 220.0;

impl ShelluneView {
    /// Whether the session record is closed: its tab is gone and only the record is
    /// left.
    pub(super) fn is_closed(&self, id: SessionId) -> bool {
        self.workspace
            .session(id)
            .is_some_and(|session| matches!(session.state(), SessionState::Closed))
    }

    /// Opens the menu of one session row where the pointer is.
    ///
    /// Like the tab menu it takes the keyboard, so Escape closes it.
    pub(super) fn open_session_menu(
        &mut self,
        id: SessionId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.remember_focus(window, cx);
        self.session_menu = Some((id, position));
        window.focus(&self.root_focus.clone());
        cx.notify();
    }

    /// Whether a session row's menu is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn session_menu_open(&self) -> bool {
        self.session_menu.is_some()
    }

    pub(super) fn close_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_menu.take().is_some() {
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Removes one session: its tab first when it still has one, then its record.
    ///
    /// A session with transfers or forwards running asks first, as its close button
    /// does; the record then stays until the user has answered, because removing it
    /// would take the question's subject away.
    pub fn remove_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if !self.is_closed(id) {
            if self.close_needs_confirmation(id) {
                self.closing = Some(id);
                cx.notify();
                return;
            }
            self.close_session(id, cx);
        }
        self.workspace.session_removed(id);
        cx.notify();
    }

    /// Removes every record whose tab was closed; open sessions are untouched.
    pub fn remove_closed_sessions(&mut self, cx: &mut Context<Self>) {
        for id in self.workspace.closed_sessions() {
            self.workspace.session_removed(id);
        }
        cx.notify();
    }

    /// Starts a closed session again: the same shell, or the same host's form.
    ///
    /// The new session takes the old record's place, so reopening does not leave a
    /// closed copy behind it. If the saved host or connection was deleted, an explicit
    /// error toast is shown and the closed record is kept so the user knows why.
    pub fn reopen_session(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(kind) = self.workspace.session(id).map(Session::kind).cloned() {
            let missing = match kind {
                SessionKind::Remote { host } => {
                    self.book.host(host).is_none()
                        && !self.unsaved.iter().any(|(sid, _)| *sid == id)
                }
                SessionKind::Rdp { host }
                | SessionKind::Vnc { host }
                | SessionKind::Serial { host }
                | SessionKind::Telnet { host } => self.book.connection(host).is_none(),
                SessionKind::Local { .. } => false,
            };
            if missing {
                let message = self.strings().session_reopen_missing_host.to_owned();
                self.toast(theme::Tone::Danger, message, None, cx);
                return;
            }
        }
        self.duplicate_session(id, window, cx);
        if self.is_closed(id) {
            self.workspace.session_removed(id);
        }
        cx.notify();
    }

    /// The quiet line above a list that holds closed records, with the button that
    /// clears them.
    pub(super) fn closed_sessions_bar(
        &self,
        sessions: &[&Session],
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let closed = sessions
            .iter()
            .filter(|session| matches!(session.state(), SessionState::Closed))
            .count();
        if closed == 0 {
            return None;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .px(metrics.scale(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "sessions.closed".to_owned())
                .child(SharedString::from(format!(
                    "{} · {closed}",
                    strings.session_closed_summary
                )))
                .child(
                    components::icon_label_button(
                        Icon::Trash,
                        strings.session_menu_remove_closed,
                        components::Variant::Ghost,
                        metrics,
                    )
                    .id("sessions.remove_closed")
                    .debug_selector(|| "sessions.remove_closed".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.remove_closed_sessions(cx);
                    })),
                ),
        )
    }

    /// The buttons at the end of a session row: remove for a closed record, and the
    /// menu with every other action.
    pub(super) fn session_row_actions(
        &self,
        id: SessionId,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let closed = self.is_closed(id);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .when(closed, |row| {
                row.child(
                    components::icon_only_button(Icon::Trash, metrics)
                        .id(("row.remove", index))
                        .debug_selector(move || format!("row.remove.{index}"))
                        .tooltip(components::tooltip(strings.session_menu_remove))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.remove_session(id, cx);
                        })),
                )
            })
            .child(
                components::icon_only_button(Icon::More, metrics)
                    .id(("row.more", index))
                    .debug_selector(move || format!("row.more.{index}"))
                    .tooltip(components::tooltip(strings.session_more))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            let position = event.position();
                            this.open_session_menu(id, position, window, cx);
                        }),
                    ),
            )
    }

    /// The menu of one session row.
    pub(super) fn session_menu_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (id, position) = self.session_menu?;
        let session = self.workspace.session(id)?;
        let metrics = self.metrics();
        let strings = self.strings();
        let viewport = window.viewport_size();
        let closed = matches!(session.state(), SessionState::Closed);
        let openable = self.pane_for(id).is_some() || self.desktop_for(id).is_some();
        let any_closed = !self.workspace.closed_sessions().is_empty();

        let mut menu = menu_card("session.menu", metrics);
        if openable {
            menu = menu.child(
                menu_entry(
                    strings.session_menu_open,
                    "session.menu.open",
                    Some(Icon::ArrowRight),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.activate_in(id, window, cx);
                })),
            );
        }
        if closed {
            menu = menu.child(
                menu_entry(
                    strings.session_menu_reopen,
                    "session.menu.reopen",
                    Some(Icon::Refresh),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.reopen_session(id, window, cx);
                })),
            );
        } else {
            menu = menu.child(
                menu_entry(
                    strings.tab_menu_duplicate,
                    "session.menu.duplicate",
                    Some(Icon::Copy),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.duplicate_session(id, window, cx);
                })),
            );
        }
        if let SessionKind::Remote { host } = session.kind().clone() {
            menu = menu.child(
                menu_entry(
                    strings.forward_open,
                    "session.menu.forwards",
                    Some(Icon::Forward),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.show_forwards_scope(crate::app::forwarding::ForwardScope::Host(host), cx);
                })),
            );
        }
        menu = menu.child(menu_divider(metrics));
        if !closed {
            menu = menu.child(
                menu_entry(
                    strings.session_menu_close,
                    "session.menu.close",
                    Some(Icon::Close),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.request_close_session(id, cx);
                })),
            );
        }
        menu = menu
            .child(
                menu_entry(
                    strings.session_menu_remove,
                    "session.menu.remove",
                    Some(Icon::Trash),
                    true,
                    true,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_menu(window, cx);
                    this.remove_session(id, cx);
                })),
            )
            .child(
                menu_entry(
                    strings.session_menu_remove_closed,
                    "session.menu.remove_closed",
                    None,
                    any_closed,
                    false,
                    metrics,
                )
                .when(any_closed, |item| {
                    item.on_click(cx.listener(|this, _event, window, cx| {
                        this.close_session_menu(window, cx);
                        this.remove_closed_sessions(cx);
                    }))
                }),
            );

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("session.menu.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.close_session_menu(window, cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(clamp_menu(
                                position,
                                viewport,
                                metrics.scale(SESSION_MENU_WIDTH),
                                px(0.0),
                            ))
                            .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                            .child(div().occlude().child(menu)),
                    ),
            ),
        )
    }

    /// Opens the head's "more" menu where the pointer pressed it (R5, R12).
    ///
    /// The low-frequency session actions live here so the head keeps one short row. What
    /// a user needs at a glance - close, split, the terminal/files switch, reconnect and
    /// save - stays on the head itself; everything that is a one-off belongs to a menu.
    pub(super) fn open_session_more(
        &mut self,
        id: SessionId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.session_menu = None;
        self.accent_hover = None;
        self.remember_focus(window, cx);
        self.session_more = Some((id, position));
        self.session_more_cursor = None;
        self.session_more_submenu.close();
        // The terminal keeps the keyboard, as it does for the tab menu: the window reads
        // the menu's keys before they reach it (ADR-6, see `session_more_key`).
        cx.notify();
    }

    /// Whether the head's more menu is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn session_more_open(&self) -> bool {
        self.session_more.is_some()
    }

    pub(super) fn close_session_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_more.take().is_some() {
            self.accent_hover = None;
            self.session_more_cursor = None;
            self.session_more_submenu.close();
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Escape on the head's "more" menu: an open submenu closes first and leaves the
    /// menu up; otherwise the menu closes (ADR-6).
    pub(super) fn escape_session_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_more_submenu.open_row().is_some() {
            self.session_more_submenu.close();
            cx.notify();
        } else {
            self.close_session_more(window, cx);
        }
    }

    /// The rows of the head's "more" menu for session `id`, in the order they are
    /// drawn and walked (ADR-6).
    ///
    /// What a narrow bar had no room for comes first, then the split row and its
    /// "Split and connect" submenu, the terminal's copy, command blocks and font row,
    /// the Tab and Tools submenus, and last Close and its "Close more" submenu. The
    /// grid size is stated in the font size's tooltip. Every command that was on the
    /// flat menu is here, at most one submenu away.
    fn session_more_rows(&self, id: SessionId, cx: &gpui::App) -> Vec<MoreRow> {
        let Some(session) = self.workspace.session(id) else {
            return Vec::new();
        };
        let closed = matches!(session.state(), SessionState::Closed);
        let mut rows = Vec::new();
        let hidden: Vec<BarControl> = self
            .session_bar_hidden(id, cx)
            .into_iter()
            .filter(|control| *control != BarControl::Close)
            .collect();
        for control in &hidden {
            rows.push(MoreRow::Action(MoreAction::Bar(*control)));
            // The bar's files switch carries the focus/dock segment too: left off a
            // narrow bar, the switch is offered here whole, that segment included.
            if *control == BarControl::Files && self.session_more_files_mode(id).is_some() {
                rows.push(MoreRow::Action(MoreAction::FilesMode));
            }
        }
        let has_terminal = self.pane_for(id).is_some() || self.desktop_for(id).is_some();
        if has_terminal && self.workspace.layout().active_pane().is_some() {
            rows.push(MoreRow::Action(MoreAction::SplitRight));
            rows.push(MoreRow::Action(MoreAction::SplitDown));
            rows.push(MoreRow::Submenu(MoreSubmenu::SplitWith));
        }
        if !rows.is_empty() {
            rows.push(MoreRow::Divider);
        }
        // The terminal's own tools - copy, the presentation and the font row - are
        // here rather than on the bar (ADR-7). Only the pane that carries this bar
        // offers them.
        if self.bar_session() == Some(id)
            && let Some(pane) = self.pane_for(id)
        {
            let enabled = pane.read(cx).tool_rows_enabled();
            for (index, enabled) in enabled.into_iter().enumerate() {
                if index == TOOL_DIVIDER_ROW {
                    continue;
                }
                rows.push(MoreRow::Tool(index, enabled));
            }
            rows.push(MoreRow::Divider);
        }
        if self.workspace.tab_of_session(id).is_some() {
            rows.push(MoreRow::Submenu(MoreSubmenu::Tab));
        } else if !closed {
            rows.push(MoreRow::Action(MoreAction::Duplicate));
        }
        rows.push(MoreRow::Submenu(MoreSubmenu::Tools));
        rows.push(MoreRow::Divider);
        if !closed {
            rows.push(MoreRow::Action(MoreAction::Close));
        }
        if !self
            .session_more_submenu_items(id, MoreSubmenu::CloseMore)
            .is_empty()
        {
            rows.push(MoreRow::Submenu(MoreSubmenu::CloseMore));
        }
        while matches!(rows.last(), Some(MoreRow::Divider)) {
            rows.pop();
        }
        rows
    }

    /// The commands of one submenu of the head's "more" menu, in order (ADR-6).
    fn session_more_submenu_items(&self, id: SessionId, submenu: MoreSubmenu) -> Vec<MoreAction> {
        let Some(session) = self.workspace.session(id) else {
            return Vec::new();
        };
        let closed = matches!(session.state(), SessionState::Closed);
        let tab = self.workspace.tab_of_session(id);
        match submenu {
            MoreSubmenu::SplitWith => vec![MoreAction::SplitRightWith, MoreAction::SplitDownWith],
            MoreSubmenu::Tab => {
                let mut items = Vec::new();
                if !closed {
                    items.push(MoreAction::Duplicate);
                }
                if let Some(tab) = tab {
                    items.push(MoreAction::Rename(tab));
                }
                let detach = tab
                    .and_then(|tab_id| self.workspace.layout().tab(tab_id))
                    .filter(|tab| tab.pane_count() >= 2)
                    .and_then(|_| {
                        self.workspace
                            .layout()
                            .leaves()
                            .into_iter()
                            .find(|leaf| leaf.session() == Some(id))
                            .map(|leaf| leaf.id())
                    });
                if let Some(pane) = detach {
                    items.push(MoreAction::Detach(pane));
                }
                items
            }
            MoreSubmenu::Tools => {
                let mut items = Vec::new();
                if let SessionKind::Remote { host } = session.kind()
                    && self.book.host(*host).is_some()
                {
                    items.push(MoreAction::Forwards(*host));
                }
                items.extend([
                    MoreAction::GlobalForwards,
                    MoreAction::Transfers,
                    MoreAction::Snippets,
                    MoreAction::Batch,
                ]);
                items
            }
            MoreSubmenu::CloseMore => {
                let tab_count = self.workspace.layout().tabs().len();
                let tab_index = tab.and_then(|tab_id| {
                    self.workspace
                        .layout()
                        .tabs()
                        .iter()
                        .position(|candidate| candidate.id() == tab_id)
                });
                let mut items = Vec::new();
                if tab_count > 1 {
                    items.push(MoreAction::CloseOthers);
                }
                if tab_index.is_some_and(|index| index + 1 < tab_count) {
                    items.push(MoreAction::CloseRight);
                }
                items
            }
        }
    }

    /// The words, selector and icon of one command of the head's "more" menu.
    fn session_more_visual(
        &self,
        id: SessionId,
        action: MoreAction,
    ) -> (&'static str, &'static str, Icon) {
        let strings = self.strings();
        let ux = crate::app::copy::ux();
        let redesign = menus_redesign_ux_for(self.workspace.locale());
        match action {
            MoreAction::Bar(control) => self.session_more_bar_visual(id, control),
            MoreAction::FilesMode => self.session_more_files_mode(id).unwrap_or((
                strings.files_mode_focus,
                "session.more.files_focus",
                Icon::Maximize,
            )),
            MoreAction::SplitRight => (
                strings.pane_split_right,
                "session.more.split_right",
                Icon::SplitRight,
            ),
            MoreAction::SplitDown => (
                strings.pane_split_down,
                "session.more.split_down",
                Icon::SplitDown,
            ),
            MoreAction::SplitRightWith => (
                redesign.split_with_right,
                "session.more.split_right_with",
                Icon::SplitRight,
            ),
            MoreAction::SplitDownWith => (
                redesign.split_with_down,
                "session.more.split_down_with",
                Icon::SplitDown,
            ),
            MoreAction::Duplicate => (
                strings.tab_menu_duplicate,
                "session.more.duplicate",
                Icon::Copy,
            ),
            MoreAction::Rename(_) => (strings.tab_menu_rename, "session.more.rename", Icon::Pencil),
            MoreAction::Detach(_) => (
                ux.pane_detach_to_tab,
                "session.more.detach_pane",
                Icon::Maximize,
            ),
            MoreAction::Forwards(_) => {
                (ux.session_forwards, "session.more.forwards", Icon::Forward)
            }
            MoreAction::GlobalForwards => (
                ux.session_global_forwards,
                "session.more.global_forwards",
                Icon::Forward,
            ),
            MoreAction::Transfers => (
                strings.nav_transfers,
                "session.more.transfers",
                Icon::Transfer,
            ),
            MoreAction::Snippets => (
                ux.terminal_snippets_menu,
                "session.more.snippets",
                Icon::Play,
            ),
            MoreAction::Batch => (ux.hosts_batch_open, "session.more.batch", Icon::Layers),
            MoreAction::Close => (
                strings.session_menu_close,
                "session.more.close",
                Icon::Close,
            ),
            MoreAction::CloseOthers => (
                strings.tab_menu_close_others,
                "session.more.close_others",
                Icon::Layers,
            ),
            MoreAction::CloseRight => (
                strings.tab_menu_close_right,
                "session.more.close_right",
                Icon::ArrowRight,
            ),
        }
    }

    /// The words, selector and icon of a submenu row of the head's "more" menu.
    fn session_more_submenu_visual(
        &self,
        submenu: MoreSubmenu,
    ) -> (&'static str, &'static str, Icon) {
        let redesign = menus_redesign_ux_for(self.workspace.locale());
        match submenu {
            MoreSubmenu::SplitWith => (
                redesign.split_with_submenu,
                "session.more.split_with",
                Icon::Plug,
            ),
            MoreSubmenu::Tab => (redesign.tab_submenu, "session.more.tab", Icon::Pencil),
            MoreSubmenu::Tools => (redesign.tools_submenu, "session.more.tools", Icon::Layers),
            MoreSubmenu::CloseMore => (
                redesign.close_more_submenu,
                "session.more.close_more",
                Icon::Close,
            ),
        }
    }

    /// Runs one command of the head's "more" menu, from its click or its key: one
    /// path, so the two cannot diverge (ADR-6). The menu closes first.
    fn run_session_more(
        &mut self,
        id: SessionId,
        action: MoreAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_session_more(window, cx);
        match action {
            MoreAction::Bar(control) => match control {
                BarControl::Reconnect => self.reconnect_session(id, cx),
                BarControl::SaveHost => self.save_quick_host(id, cx),
                BarControl::Close => self.request_close_session(id, cx),
                BarControl::Files => {
                    let open = self.files.is_open(id);
                    self.toggle_files(id, cx);
                    if open {
                        self.reclaim_focus(window, cx);
                    }
                }
                BarControl::Snippets => self.open_snippet_picker_for(id, cx),
                BarControl::Notes => self.toggle_notes_side_panel(cx),
                BarControl::Ai => self.toggle_ai_side_panel(cx),
            },
            MoreAction::FilesMode => self.files_toggle_focus(cx),
            MoreAction::SplitRight => self.split_active(SplitAxis::LeftRight, window, cx),
            MoreAction::SplitDown => self.split_active(SplitAxis::TopBottom, window, cx),
            MoreAction::SplitRightWith => {
                let _ = self.workspace.layout_mut().focus_session(id);
                self.open_launcher_for(super::LauncherTarget::SplitRight, window, cx);
            }
            MoreAction::SplitDownWith => {
                let _ = self.workspace.layout_mut().focus_session(id);
                self.open_launcher_for(super::LauncherTarget::SplitDown, window, cx);
            }
            MoreAction::Duplicate => self.duplicate_session(id, window, cx),
            MoreAction::Rename(tab) => self.open_tab_rename(tab, window, cx),
            MoreAction::Detach(pane) => {
                self.detach_pane_to_tab(pane, window, cx);
            }
            MoreAction::Forwards(host) => {
                self.show_forwards_scope(crate::app::forwarding::ForwardScope::Host(host), cx);
            }
            MoreAction::GlobalForwards => self.open_global_forwards(window, cx),
            MoreAction::Transfers => self.open_tool(super::shell::Tool::Transfers, cx),
            MoreAction::Snippets => self.open_snippets(false, cx),
            MoreAction::Batch => self.open_batch_tool(cx),
            MoreAction::Close => self.request_close_session(id, cx),
            MoreAction::CloseOthers => self.close_other_tabs(id, cx),
            MoreAction::CloseRight => self.close_tabs_after(id, cx),
        }
    }

    /// What closes the head's "more" menu, for a tool of the pane that runs in it.
    fn session_more_closer(&self, cx: &mut Context<Self>) -> crate::app::terminal::MenuCloser {
        let weak = cx.entity().downgrade();
        crate::app::terminal::MenuCloser::Window(std::rc::Rc::new(
            move |window: &mut Window, app: &mut gpui::App| {
                let _ = weak.update(app, |view, cx| view.close_session_more(window, cx));
            },
        ))
    }

    /// One key while the head's "more" menu is open (ADR-6). The terminal under it
    /// keeps the keyboard, so the window reads the menu's keys first: Up and Down walk
    /// the rows, Right or Enter open a submenu and move into it, Left goes back, and
    /// Enter or Space run a row. Says whether the key was the menu's.
    pub(super) fn session_more_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, _)) = self.session_more else {
            return false;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() || keystroke.modifiers.shift {
            return false;
        }
        let key = keystroke.key.as_str();
        if !matches!(
            key,
            "up" | "down" | "left" | "right" | "home" | "end" | "enter" | "space"
        ) {
            return false;
        }
        if event.is_held && matches!(key, "enter" | "space") {
            return true;
        }
        let rows = self.session_more_rows(id, cx);
        if let Some(open) = self.session_more_submenu.open_row()
            && self.session_more_submenu.keyboard_inside()
        {
            let submenu = match rows.get(open) {
                Some(MoreRow::Submenu(submenu)) => *submenu,
                _ => {
                    self.session_more_submenu.close();
                    cx.notify();
                    return true;
                }
            };
            let items = self.session_more_submenu_items(id, submenu);
            match self.session_more_submenu.key(key, items.len()) {
                components::SubmenuKey::Activate(row) => {
                    if let Some(action) = items.get(row).copied() {
                        self.run_session_more(id, action, window, cx);
                    }
                }
                components::SubmenuKey::Moved | components::SubmenuKey::Back => cx.notify(),
                components::SubmenuKey::Ignored => {}
            }
            return true;
        }
        let selectable: Vec<bool> = rows.iter().map(MoreRow::selectable).collect();
        let step = |current: Option<usize>, delta: isize| -> Option<usize> {
            let count = selectable.len() as isize;
            if count == 0 || !selectable.iter().any(|row| *row) {
                return None;
            }
            let mut at = match current {
                Some(at) => at as isize,
                None if delta > 0 => -1,
                None => count,
            };
            loop {
                at = (at + delta).rem_euclid(count);
                if selectable[at as usize] {
                    return Some(at as usize);
                }
            }
        };
        match key {
            "down" => self.session_more_cursor = step(self.session_more_cursor, 1),
            "up" => self.session_more_cursor = step(self.session_more_cursor, -1),
            "home" => self.session_more_cursor = selectable.iter().position(|row| *row),
            "end" => self.session_more_cursor = selectable.iter().rposition(|row| *row),
            "left" => {}
            "right" | "enter" | "space" => {
                let Some(index) = self.session_more_cursor else {
                    return true;
                };
                match rows.get(index).copied() {
                    Some(MoreRow::Submenu(_)) => {
                        if key == "right" {
                            self.session_more_submenu.parent_key(key, index, true);
                        } else {
                            self.session_more_submenu.open_now(index, true);
                        }
                    }
                    Some(MoreRow::Action(action)) if key != "right" => {
                        self.run_session_more(id, action, window, cx);
                        return true;
                    }
                    Some(MoreRow::Tool(row, true)) if key != "right" => {
                        let closer = self.session_more_closer(cx);
                        if let Some(pane) = self.pane_for(id).cloned() {
                            pane.update(cx, |pane, cx| {
                                pane.activate_tool_row(row, closer, window, cx);
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Waits the submenu hover delay, then lets the "more" menu's submenus act on
    /// `token` (ADR-6).
    fn after_session_more_delay(&mut self, token: Option<u64>, cx: &mut Context<Self>) {
        let Some(token) = token else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(components::SUBMENU_HOVER_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.session_more_submenu.fire(token) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The hover of row `index` of the head's "more" menu, which opens its submenu
    /// after the delay or closes another one.
    fn session_more_hover(
        &self,
        index: usize,
        has_submenu: bool,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, hovered: &bool, _window, cx| {
            if *hovered {
                let token = this.session_more_submenu.hover_row(index, has_submenu);
                this.after_session_more_delay(token, cx);
                cx.notify();
            }
        })
    }

    /// The menu of the session on the head (ADR-6).
    pub(super) fn session_more_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (id, position) = self.session_more?;
        self.workspace.session(id)?;
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let rows = self.session_more_rows(id, cx);
        let cursor = self
            .session_more_cursor
            .filter(|_| !self.session_more_submenu.keyboard_inside());
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let marked = theme::swatch_over(palette::SURFACE_SELECTED, palette::RAISED);
        let fg = theme::swatch(palette::TEXT_PRIMARY);

        let mut menu = menu_card("session.more.menu", metrics);
        let mut tools_drawn = false;
        for (index, row) in rows.iter().copied().enumerate() {
            match row {
                MoreRow::Divider => menu = menu.child(menu_divider(metrics)),
                MoreRow::Action(MoreAction::SplitDown) => {}
                MoreRow::Action(MoreAction::SplitRight) => {
                    // One compact row of two halves: split right, split down.
                    let down = index + 1;
                    let split_button = |selector: &'static str,
                                        icon_kind: Icon,
                                        label: &'static str,
                                        selected: bool| {
                        div()
                            .id(selector)
                            .debug_selector(move || selector.to_owned())
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_center()
                            .gap(metrics.scale(spacing::HALF))
                            .h(metrics.compact_control_height())
                            .px(metrics.scale(spacing::TIGHT))
                            .rounded(px(theme::radius::SMALL))
                            .text_size(metrics.label_size())
                            .text_color(fg)
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .when(selected, |button| button.bg(marked))
                            .when(!selected, |button| {
                                button.hover(move |style| style.bg(hover))
                            })
                            .child(crate::app::icons::icon(
                                icon_kind,
                                metrics.small_icon_size(),
                                fg,
                            ))
                            .child(label)
                    };
                    let (right_label, right_selector, right_icon) =
                        self.session_more_visual(id, MoreAction::SplitRight);
                    let (down_label, down_selector, down_icon) =
                        self.session_more_visual(id, MoreAction::SplitDown);
                    menu = menu.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(metrics.scale(spacing::HALF))
                            .child(
                                split_button(
                                    right_selector,
                                    right_icon,
                                    right_label,
                                    cursor == Some(index),
                                )
                                .on_hover(self.session_more_hover(index, false, cx))
                                .on_click(cx.listener(
                                    move |this, _event, window, cx| {
                                        this.run_session_more(
                                            id,
                                            MoreAction::SplitRight,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                split_button(
                                    down_selector,
                                    down_icon,
                                    down_label,
                                    cursor == Some(down),
                                )
                                .on_hover(self.session_more_hover(down, false, cx))
                                .on_click(cx.listener(
                                    move |this, _event, window, cx| {
                                        this.run_session_more(
                                            id,
                                            MoreAction::SplitDown,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    );
                }
                MoreRow::Tool(..) => {
                    if tools_drawn {
                        continue;
                    }
                    tools_drawn = true;
                    // The tools rows are drawn by the pane, in one block; the keyboard's
                    // row in them is told by its index among the tools rows.
                    let first = index;
                    let highlight = cursor.and_then(|at| match rows.get(at) {
                        Some(MoreRow::Tool(row, _)) if at >= first => Some(*row),
                        _ => None,
                    });
                    if let Some(pane) = self.pane_for(id).cloned() {
                        let closer = self.session_more_closer(cx);
                        let entries = pane.update(cx, |pane, cx| {
                            pane.tool_entries(metrics, closer, highlight, cx)
                        });
                        menu = menu.child(
                            div()
                                .id("session.more.tools_block")
                                .flex()
                                .flex_col()
                                .on_hover(self.session_more_hover(first, false, cx))
                                .children(entries),
                        );
                    }
                }
                MoreRow::Action(action) => {
                    let (label, selector, icon) = self.session_more_visual(id, action);
                    menu = menu.child(
                        components::menu_entry_selected(
                            label,
                            selector,
                            Some(icon),
                            true,
                            false,
                            cursor == Some(index),
                            metrics,
                        )
                        .on_hover(self.session_more_hover(index, false, cx))
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.run_session_more(id, action, window, cx);
                            },
                        )),
                    );
                }
                MoreRow::Submenu(submenu) => {
                    let (label, selector, icon) = self.session_more_submenu_visual(submenu);
                    let places = self.session_more_rows.clone();
                    menu = menu.child(
                        components::menu_submenu_entry(
                            label,
                            selector,
                            Some(icon),
                            true,
                            cursor == Some(index),
                            index,
                            &self.session_more_submenu,
                            None,
                            true,
                            metrics,
                        )
                        .child(
                            gpui::canvas(
                                move |bounds, _window, _cx| {
                                    places.borrow_mut().insert(index, bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .on_hover(self.session_more_hover(index, true, cx))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.session_more_submenu.open_now(index, false);
                                cx.notify();
                            },
                        )),
                    );
                }
            }
        }
        let submenu = self.session_more_submenu.open_row().and_then(|open| {
            let MoreRow::Submenu(submenu) = rows.get(open).copied()? else {
                return None;
            };
            let place = self.session_more_rows.borrow().get(&open).copied()?;
            Some(self.session_more_submenu_panel(id, submenu, place, viewport, cx))
        });

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("session.more.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.close_session_more(window, cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(clamp_menu(
                                position,
                                viewport,
                                metrics.scale(SPLIT_MENU_WIDTH),
                                px(0.0),
                            ))
                            .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                            .child(
                                div().occlude().child(
                                    // A small window at 200% can still be shorter than
                                    // the menu: it scrolls rather than running past the
                                    // window's edge.
                                    menu.id("session.more.scroll")
                                        .max_h(viewport.height - metrics.scale(spacing::BASE))
                                        .overflow_y_scroll(),
                                ),
                            ),
                    )
                    .children(submenu),
            ),
        )
    }

    /// The open submenu of the head's "more" menu, beside its row (ADR-6).
    fn session_more_submenu_panel(
        &self,
        id: SessionId,
        submenu: MoreSubmenu,
        place: gpui::Bounds<Pixels>,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let metrics = self.metrics();
        let card: &'static str = match submenu {
            MoreSubmenu::SplitWith => "session.more.split_with.menu",
            MoreSubmenu::Tab => "session.more.tab.menu",
            MoreSubmenu::Tools => "session.more.tools.menu",
            MoreSubmenu::CloseMore => "session.more.close_more.menu",
        };
        let mut panel = components::submenu_card(card, metrics)
            .id(card)
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.session_more_submenu.hover_submenu();
                    cx.notify();
                }
            }));
        for (row, action) in self
            .session_more_submenu_items(id, submenu)
            .into_iter()
            .enumerate()
        {
            let (label, selector, icon) = self.session_more_visual(id, action);
            panel = panel.child(
                components::menu_entry_selected(
                    label,
                    selector,
                    Some(icon),
                    true,
                    false,
                    self.session_more_submenu.highlight() == Some(row),
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.run_session_more(id, action, window, cx);
                })),
            );
            // The tab's colour is a row of swatches under its name, as before.
            if let MoreAction::Rename(tab) = action {
                panel =
                    panel.child(self.tab_accent_choices(tab, super::AccentRow::SessionMore, cx));
            }
        }
        crate::app::terminal::submenu_beside(place, viewport, panel.into_any_element(), metrics)
    }

    /// The words, selector and icon of the focus/dock segment of the files switch,
    /// when the bar would draw one: the session's files are open in a window with room
    /// to dock (R9, R14). It says what the press gives, as the segment does.
    fn session_more_files_mode(&self, id: SessionId) -> Option<(&'static str, &'static str, Icon)> {
        if !self.files.is_open(id) || !self.files_dock_capable() {
            return None;
        }
        let strings = self.strings();
        Some(if self.files_focused() {
            (
                strings.files_mode_dock,
                "session.more.files_dock",
                Icon::Terminal,
            )
        } else {
            (
                strings.files_mode_focus,
                "session.more.files_focus",
                Icon::Maximize,
            )
        })
    }

    /// The words, selector and icon of a control of the bar that the bar had no room
    /// for.
    fn session_more_bar_visual(
        &self,
        id: SessionId,
        control: BarControl,
    ) -> (&'static str, &'static str, Icon) {
        let strings = self.strings();
        let files_open = self.files.is_open(id);
        match control {
            BarControl::Reconnect => (
                strings.session_reconnect,
                "session.more.reconnect",
                Icon::Refresh,
            ),
            BarControl::SaveHost => (
                strings.quick_save_host,
                "session.more.save_host",
                Icon::Server,
            ),
            BarControl::Close => (strings.session_close, "session.more.bar_close", Icon::Close),
            BarControl::Files if files_open => (
                crate::app::copy::ux().settings_terminal,
                "session.more.terminal",
                Icon::Terminal,
            ),
            BarControl::Files => (strings.files_open, "session.more.files", Icon::Folder),
            BarControl::Snippets => (
                crate::app::copy::snippet_vars_for(self.workspace.locale()).picker_title,
                "session.more.bar_snippets",
                Icon::Play,
            ),
            BarControl::Notes => (
                crate::app::copy::notes_for(self.workspace.locale()).title,
                "session.more.notes",
                Icon::File,
            ),
            BarControl::Ai => (
                crate::app::copy::ai_for(self.workspace.locale()).panel_title,
                "session.more.ai",
                Icon::Sparkle,
            ),
        }
    }

    /// How many lines the open "more" menu's top level draws - the split row and the
    /// font row each one, the hairlines none - for a test.
    #[cfg(test)]
    pub fn session_more_row_count_for_test(&self, cx: &gpui::App) -> Option<usize> {
        let (id, _) = self.session_more?;
        let rows = self.session_more_rows(id, cx);
        let lines = rows
            .iter()
            .filter(|row| match row {
                MoreRow::Divider | MoreRow::Action(MoreAction::SplitDown) => false,
                // The three font rows are one line.
                MoreRow::Tool(index, _) => *index <= 3,
                MoreRow::Action(_) | MoreRow::Submenu(_) => true,
            })
            .count();
        Some(lines)
    }

    /// The row index of a submenu of the open "more" menu - "split_with", "tab",
    /// "tools" or "close_more" - for a test.
    #[cfg(test)]
    pub fn session_more_row_of_for_test(&self, cx: &gpui::App, name: &str) -> Option<usize> {
        let (id, _) = self.session_more?;
        let wanted = match name {
            "split_with" => MoreSubmenu::SplitWith,
            "tab" => MoreSubmenu::Tab,
            "tools" => MoreSubmenu::Tools,
            "close_more" => MoreSubmenu::CloseMore,
            _ => return None,
        };
        self.session_more_rows(id, cx)
            .iter()
            .position(|row| *row == MoreRow::Submenu(wanted))
    }

    /// The keyboard row of the head's "more" menu and whether the keys are in its
    /// submenu, for a test.
    #[cfg(test)]
    pub fn session_more_keys_for_test(&self) -> (Option<usize>, Option<usize>, bool) {
        (
            self.session_more_cursor,
            self.session_more_submenu.open_row(),
            self.session_more_submenu.keyboard_inside(),
        )
    }

    /// The right-click handler of a session row.
    pub(super) fn session_row_menu_listener(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            this.open_session_menu(id, event.position, window, cx);
        })
    }
}

/// The mouse button a row's menu opens with.
pub(super) const MENU_BUTTON: MouseButton = MouseButton::Right;

/// The index of the hairline among the pane's tools rows, which the session's menu
/// does not walk.
const TOOL_DIVIDER_ROW: usize = 2;

/// One row of the head's "more" menu, as the keyboard walks it (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoreRow {
    /// The hairline between groups.
    Divider,
    /// A command.
    Action(MoreAction),
    /// A tools row of the pane, by its index among the tools rows, with whether it can
    /// be activated.
    Tool(usize, bool),
    /// A row that opens a submenu.
    Submenu(MoreSubmenu),
}

impl MoreRow {
    /// Whether the keyboard stops on the row.
    fn selectable(&self) -> bool {
        match self {
            Self::Divider => false,
            Self::Tool(_, enabled) => *enabled,
            Self::Action(_) | Self::Submenu(_) => true,
        }
    }
}

/// The submenus of the head's "more" menu (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoreSubmenu {
    /// Split and connect something else there.
    SplitWith,
    /// The tab's own commands.
    Tab,
    /// The window's tools.
    Tools,
    /// Closing the other tabs.
    CloseMore,
}

/// A command of the head's "more" menu or one of its submenus (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoreAction {
    Bar(BarControl),
    FilesMode,
    SplitRight,
    SplitDown,
    SplitRightWith,
    SplitDownWith,
    Duplicate,
    Rename(TabId),
    Detach(PaneId),
    Forwards(HostId),
    GlobalForwards,
    Transfers,
    Snippets,
    Batch,
    Close,
    CloseOthers,
    CloseRight,
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    /// Opens the head's "more" menu of the session on screen where a press on its ⋯
    /// at `position` would, for a capture (ADR-6). Nothing in it is run.
    pub fn capture_open_session_more(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let id = self
            .active
            .ok_or_else(|| "no session on screen to open its more menu for".to_owned())?;
        self.open_session_more(id, position, window, cx);
        Ok(())
    }
}
