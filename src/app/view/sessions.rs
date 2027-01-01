//! Managing the session records listed on the local shells and sessions pages.
//!
//! A tab that is closed leaves its session behind as a record ("closed"), so the list
//! says what ran. Without a way to act on those records the list only grows; this is
//! where a record is opened, reopened, closed or removed, from the row's own buttons
//! or from its context menu, and where every closed record is cleared at once.

use gpui::prelude::*;
use gpui::{Context, Div, MouseButton, Pixels, Point, SharedString, Stateful, Window, div, px};
use shellune_core::{HostId, Session, SessionId, SessionKind, SessionState, SplitAxis};

use super::overlays::clamp_menu;
use super::shell::BarControl;
use super::{LockedTabClose, ShelluneView};
use crate::app::components;
use crate::app::copy::menus_redesign_ux::menus_redesign_ux_for;
use crate::app::copy::sessions_ux::sessions_ux_for;
use crate::app::icons::Icon;
use crate::app::nav::Destination;
use crate::app::terminal::FontStep;
use crate::app::theme::{self, palette, spacing};
use crate::app::workspace::SectionState;
use shellune_terminal::TerminalCharset;

// The menu pieces are the shared components: a session row's menu is the same object as
// every other context menu.
use crate::app::components::{menu_card, menu_divider, menu_entry};

/// The width a session row's menu is kept inside the window by, before zoom.
const SESSION_MENU_WIDTH: f32 = 210.0;

const SESSION_MORE_WIDTH: f32 = 264.0;
// The session identity and its divider precede the keyboard-selectable rows.
const SESSION_MORE_HEADER_ITEMS: usize = 2;

impl ShelluneView {
    /// Watches the session management page's search field (R7).
    pub(super) fn bind_sessions_search(&mut self, cx: &mut Context<Self>) {
        let search = self.sessions_search.clone();
        cx.observe(&search, |view, field, cx| {
            let query = field.read(cx).text().to_owned();
            if view.sessions_query != query {
                view.sessions_query = query;
                cx.notify();
            }
        })
        .detach();
    }

    /// Whether any session in this window can be started again (R7).
    pub(super) fn has_reconnectable_sessions(&self) -> bool {
        self.workspace
            .sessions()
            .items()
            .iter()
            .any(|session| self.may_reconnect_session(session.id()))
    }

    /// Whether any session in this window is still open, rather than a closed record (R7).
    pub(super) fn has_open_sessions(&self) -> bool {
        self.workspace
            .sessions()
            .items()
            .iter()
            .any(|session| !matches!(session.state(), SessionState::Closed))
    }

    /// Reconnects every ended session in this window through the single-session path (R7).
    pub fn reconnect_all_sessions(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<SessionId> = self
            .workspace
            .sessions()
            .items()
            .iter()
            .filter(|session| self.may_reconnect_session(session.id()))
            .map(Session::id)
            .collect();
        for id in ids {
            self.reconnect_session(id, cx);
        }
    }

    /// Disconnects every open session in this window, keeping closed records (R7).
    ///
    /// Locked tabs and busy sessions are confirmed the way closing one session or tab
    /// asks; the records stay in the session management page as closed.
    pub fn disconnect_all_sessions(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<SessionId> = self
            .workspace
            .sessions()
            .items()
            .iter()
            .filter(|session| !matches!(session.state(), SessionState::Closed))
            .map(Session::id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let any_locked = ids.iter().any(|id| {
            self.workspace
                .tab_of_session(*id)
                .and_then(|tab| self.workspace.layout().tab(tab))
                .is_some_and(|tab| tab.locked())
        });
        if any_locked {
            self.closing_locked = Some(LockedTabClose {
                tabs: Vec::new(),
                sessions: ids,
                close_tabs: false,
            });
            cx.notify();
            return;
        }
        self.close_sessions(ids, cx);
    }

    /// The sessions the session management page shows after its search and filter (R7).
    fn sessions_visible(&self) -> Vec<&Session> {
        let locale = self.workspace.locale();
        let strings = self.strings();
        let words: Vec<String> = self
            .sessions_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.workspace
            .sessions()
            .items()
            .iter()
            .filter(|session| {
                if self.sessions_connected_only
                    && !matches!(session.state(), SessionState::Connected)
                {
                    return false;
                }
                if words.is_empty() {
                    return true;
                }
                let title = self.tab_label(session.id()).0;
                let auto = self.tab_auto_title(session.id());
                let target = self.target_of(session);
                let kind = theme::session_kind_label(session.kind(), strings.local_shell_fallback);
                let state = self.session_display_state(session, locale);
                let haystack = format!("{title} {auto} {target} {kind} {state}").to_lowercase();
                words.iter().all(|word| haystack.contains(word))
            })
            .collect()
    }

    /// Clears the session management page's search and connected-only filter (R7).
    fn clear_sessions_filter(&mut self, cx: &mut Context<Self>) {
        self.sessions_search
            .update(cx, |field, cx| field.set_text(String::new(), cx));
        self.sessions_query.clear();
        self.sessions_connected_only = false;
        cx.notify();
    }

    /// The session management page (R7): every session record in this window, with a
    /// name/host search, a connected-only switch and the existing row actions.
    pub(super) fn sessions_page(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = sessions_ux_for(self.workspace.locale());
        let state = self.workspace.state(Destination::Sessions);
        let total = self.workspace.sessions().items().len();
        let visible = self.sessions_visible();
        let narrowed = !self.sessions_query.trim().is_empty() || self.sessions_connected_only;
        let count = narrowed.then(|| {
            components::page_count(format!("{} / {}", visible.len(), total), metrics)
                .into_any_element()
        });
        let header = components::page_header(strings.nav_sessions, count, None, metrics)
            .px(self.page_margin());
        let focused = self
            .sessions_search
            .read(cx)
            .focus_handle()
            .is_focused(window);
        let search = div()
            .flex_1()
            .min_w(metrics.scale(200.0))
            .debug_selector(|| "sessions.search".to_owned())
            .child(components::search_field(
                self.sessions_search.clone().into_any_element(),
                None,
                None,
                if focused {
                    components::ControlState::Focused
                } else {
                    components::ControlState::Resting
                },
                metrics,
            ));
        let toggle = components::checkbox(
            "sessions.connected_only",
            words.connected_only,
            self.sessions_connected_only,
            metrics,
        )
        .h(metrics.control_height())
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sessions_connected_only = !this.sessions_connected_only;
            cx.notify();
        }));
        let toolbar = div()
            .debug_selector(|| "sessions.toolbar".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .px(self.page_margin())
            .child(search)
            .child(toggle);
        let body = if matches!(state, SectionState::Loading | SectionState::Failed) || total == 0 {
            self.section_card(Destination::Sessions, state)
        } else if visible.is_empty() {
            let clear =
                components::compact_button(words.clear_filter, components::Variant::Ghost, metrics)
                    .id("sessions.clear_filter")
                    .debug_selector(|| "sessions.clear_filter".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.clear_sessions_filter(cx);
                    }));
            div()
                .debug_selector(|| "sessions.empty".to_owned())
                .child(components::empty_state(
                    Icon::Search,
                    words.no_match,
                    Some(SharedString::from(words.no_match_body)),
                    Some(clear.into_any_element()),
                    metrics,
                ))
        } else {
            let list = div()
                .debug_selector(|| "sessions.list".to_owned())
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::TIGHT));
            self.session_rows_from(list, &visible, cx)
        };
        let column = components::centered_page_column(self.home_content_max_width(), metrics)
            .flex_1()
            .min_h_0()
            .child(header)
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(self.page_margin())
                    .pb(self.page_margin())
                    .gap(metrics.space(spacing::SNUG))
                    .child(body),
            );
        div()
            .id("sessions.scroll")
            .debug_selector(|| "sessions.page".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(column)
    }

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
        self.session_more_rows.borrow_mut().clear();
        self.session_more = Some((id, position));
        self.session_more_cursor = None;
        self.session_more_scroll = gpui::ScrollHandle::new();
        self.session_more_submenu.close();
        // The terminal keeps the keyboard, as it does for the tab menu: the window reads
        // the menu's keys before they reach it (ADR-6, see `session_more_key`).
        cx.notify();
    }

    /// Opens the "more" menu of the terminal or remote desktop that has the keyboard, at
    /// the end of its bar and with the first row marked, so everything in it is reached
    /// without a pointer (R1, R9).
    pub(super) fn open_session_more_from_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session_more.is_some() {
            return;
        }
        let Some((id, position)) = window
            .focused(cx)
            .and_then(|focus| self.session_of_work_focus(&focus))
            .and_then(|id| {
                if let Some(pane) = self.pane_for(id) {
                    return Some((id, pane.read(cx).menu_corner()?));
                }
                // A remote desktop that fills the window has no bar and no menu.
                self.desktop_for(id)?;
                let corner = window.viewport_size();
                self.desktop_fullscreen
                    .is_none()
                    .then_some((id, gpui::point(corner.width, corner.height)))
            })
        else {
            return;
        };
        self.open_session_more(id, position, window, cx);
        self.session_more_cursor = self
            .session_more_rows(id, cx)
            .into_iter()
            .find(MoreRow::selectable);
    }

    /// Where the keyboard's row is in `rows`, if it is still there.
    fn session_more_at(&self, rows: &[MoreRow]) -> Option<usize> {
        let mark = self.session_more_cursor?;
        rows.iter().position(|row| match (row, mark) {
            // A step that reached its end is still the same step.
            (MoreRow::Font(step, _), MoreRow::Font(marked, _)) => *step == marked,
            _ => *row == mark,
        })
    }

    /// Notes which command of the open submenu the keyboard is on.
    fn mark_session_more_sub(&mut self, items: &[(MoreAction, bool)]) {
        self.session_more_sub_cursor = self
            .session_more_submenu
            .highlight()
            .and_then(|row| items.get(row))
            .map(|(action, _)| *action);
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
    /// drawn and walked (ADR-1).
    ///
    /// The bar's controls that a narrow window folded come first, then what is done with
    /// the session by purpose, the font size, and Close last. A submenu with nothing to
    /// run in it is left out.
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
        if !rows.is_empty() {
            rows.push(MoreRow::Divider);
        }
        let submenu = |submenu| {
            self.session_more_submenu_items(id, submenu, cx)
                .iter()
                .any(|(_, enabled)| *enabled)
                .then_some(MoreRow::Submenu(submenu))
        };
        // What is run in this session, what it is connected with, how it is shown.
        if self.right_click_pastes(id)
            && self
                .pane_for(id)
                .is_some_and(|pane| pane.read(cx).can_search())
        {
            rows.push(MoreRow::Action(MoreAction::Find));
        }
        rows.extend(submenu(MoreSubmenu::Snippets));
        if self.command_history_enabled() && self.pane_for(id).is_some() {
            rows.push(MoreRow::Action(MoreAction::CommandHistory));
        }
        if self.pane_for(id).is_some() {
            rows.push(MoreRow::Action(MoreAction::Composer));
            rows.push(MoreRow::Action(MoreAction::Broadcast));
        }
        rows.extend(submenu(MoreSubmenu::Logs));
        rows.push(MoreRow::Divider);
        rows.extend(submenu(MoreSubmenu::Transfers));
        rows.push(MoreRow::Action(MoreAction::Batch));
        rows.push(MoreRow::Divider);
        rows.extend(submenu(MoreSubmenu::Split));
        rows.extend(submenu(MoreSubmenu::Display));
        if self.can_focus_mode() {
            rows.push(MoreRow::Action(MoreAction::FocusMode));
        }
        if let Some(pane) = self.pane_for(id) {
            for (step, enabled) in pane.read(cx).font_steps_enabled() {
                rows.push(MoreRow::Font(step, enabled));
            }
            rows.push(MoreRow::Divider);
            for charset in TerminalCharset::ALL {
                rows.push(MoreRow::Action(MoreAction::Charset(charset)));
            }
        }
        if !closed {
            rows.push(MoreRow::Divider);
            rows.push(MoreRow::Action(MoreAction::Close));
        }
        rows
    }

    /// Whether session `id` is a terminal without a right-click menu, whose Find and
    /// Split therefore belong in "⋯".
    fn right_click_pastes(&self, id: SessionId) -> bool {
        self.terminal_right_click == crate::app::terminal::TerminalRightClick::Paste
            && self.pane_for(id).is_some()
    }

    /// The commands of one submenu of the head's "more" menu, in order, each with
    /// whether it can run now (ADR-1).
    fn session_more_submenu_items(
        &self,
        id: SessionId,
        submenu: MoreSubmenu,
        cx: &gpui::App,
    ) -> Vec<(MoreAction, bool)> {
        let Some(session) = self.workspace.session(id) else {
            return Vec::new();
        };
        let pane = self.pane_for(id).map(|pane| pane.read(cx));
        match submenu {
            MoreSubmenu::Snippets => {
                let mut items = Vec::new();
                if pane.is_some() {
                    items.push((MoreAction::InsertSnippet, true));
                }
                items.push((MoreAction::Snippets, true));
                if pane.is_some() {
                    items.push((MoreAction::ToggleSnippetQuickBar, true));
                }
                items
            }
            MoreSubmenu::Logs => pane.map_or_else(Vec::new, |pane| {
                vec![
                    if pane.logging().is_some() {
                        (MoreAction::LogStop, true)
                    } else {
                        (MoreAction::LogStart, pane.can_start_log())
                    },
                    (MoreAction::LogHistory, true),
                ]
            }),
            // A terminal has them in its right-click menu, unless that button pastes; the
            // right button of a remote desktop is the remote computer's (R2).
            MoreSubmenu::Split if self.desktop_for(id).is_some() || self.right_click_pastes(id) => {
                vec![
                    (MoreAction::Split(SplitAxis::LeftRight), true),
                    (MoreAction::Split(SplitAxis::TopBottom), true),
                    (MoreAction::SplitWith(SplitAxis::LeftRight), true),
                    (MoreAction::SplitWith(SplitAxis::TopBottom), true),
                ]
            }
            MoreSubmenu::Split => Vec::new(),
            MoreSubmenu::Transfers => {
                let mut items = vec![(MoreAction::Transfers, true)];
                // The way to what a drop does without a pointer - the menu opens from
                // the keyboard too - and on SSH the way to trzsz beside the file channel
                // a drop uses (R8).
                if let Some(pane) = pane {
                    items.push((MoreAction::TrzszUpload, pane.can_send_trzsz()));
                }
                if let SessionKind::Remote { host } = session.kind()
                    && self.book.host(*host).is_some()
                {
                    items.push((MoreAction::Forwards(*host), true));
                }
                items.push((MoreAction::GlobalForwards, true));
                items
            }
            MoreSubmenu::Display => pane.map_or_else(Vec::new, |_| {
                // Folded off a narrow bar, the drawer leads the menu itself.
                let folded = self
                    .session_bar_hidden(id, cx)
                    .contains(&BarControl::Drawer);
                (!folded)
                    .then_some((MoreAction::BottomDrawer, true))
                    .into_iter()
                    .chain([
                        (MoreAction::CommandBlocks, true),
                        (MoreAction::Highlights, true),
                    ])
                    .collect()
            }),
        }
    }

    /// The words, selector and icon of one command of the head's "more" menu.
    fn session_more_visual(
        &self,
        id: SessionId,
        action: MoreAction,
    ) -> (&'static str, &'static str, Icon) {
        let locale = self.workspace.locale();
        let strings = self.strings();
        let ux = crate::app::copy::ux_for(locale);
        let ops = crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let wb = crate::app::copy::workbench_ux::workbench_ux_for(locale);
        let redesign = menus_redesign_ux_for(locale);
        match action {
            MoreAction::Bar(control) => self.session_more_bar_visual(id, control),
            MoreAction::FilesMode => self.session_more_files_mode(id).unwrap_or((
                strings.files_mode_focus,
                "session.more.files_focus",
                Icon::Maximize,
            )),
            MoreAction::Find => (strings.terminal_search, "session.more.find", Icon::Search),
            MoreAction::FocusMode => (ux.focus_mode_enter, "session.more.focus_mode", Icon::Focus),
            MoreAction::Broadcast => (
                wb.terminal_bar_broadcast,
                "session.more.broadcast",
                Icon::Broadcast,
            ),
            MoreAction::BottomDrawer => {
                (wb.drawer_title, "session.more.bottom_drawer", Icon::Layers)
            }
            MoreAction::InsertSnippet => (
                redesign.insert_snippet,
                "session.more.bar_snippets",
                Icon::Play,
            ),
            MoreAction::Snippets => (
                redesign.manage_snippets,
                "session.more.snippets",
                Icon::TabList,
            ),
            MoreAction::ToggleSnippetQuickBar => (
                redesign.snippet_bar,
                "session.more.snippet_quick_bar",
                Icon::Star,
            ),
            MoreAction::CommandHistory => (
                ops.history_open_menu,
                "session.more.command_history",
                Icon::Clock,
            ),
            MoreAction::Composer => (
                ops.composer_menu_entry,
                "session.more.composer",
                Icon::Pencil,
            ),
            MoreAction::LogStart => (ux.terminal_log_start, "session.more.log_start", Icon::Play),
            MoreAction::LogStop => (ux.terminal_log_stop, "session.more.log_stop", Icon::Stop),
            MoreAction::LogHistory => (redesign.view_logs, "session.more.log_history", Icon::Clock),
            MoreAction::Batch => (ux.hosts_batch_open, "session.more.batch", Icon::Layers),
            MoreAction::Split(SplitAxis::LeftRight) => (
                strings.pane_split_right,
                "session.more.split_right",
                Icon::SplitRight,
            ),
            MoreAction::Split(SplitAxis::TopBottom) => (
                strings.pane_split_down,
                "session.more.split_down",
                Icon::SplitDown,
            ),
            MoreAction::SplitWith(SplitAxis::LeftRight) => (
                ux.host_connect_split_right,
                "session.more.split_right_with",
                Icon::SplitRight,
            ),
            MoreAction::SplitWith(SplitAxis::TopBottom) => (
                ux.host_connect_split_down,
                "session.more.split_down_with",
                Icon::SplitDown,
            ),
            MoreAction::Transfers => (
                strings.nav_transfers,
                "session.more.transfers",
                Icon::Transfer,
            ),
            MoreAction::TrzszUpload => (
                crate::app::copy::inband_for(locale).menu_upload,
                "session.more.trzsz_upload",
                Icon::Upload,
            ),
            MoreAction::Forwards(_) => (
                redesign.host_forwards,
                "session.more.forwards",
                Icon::Forward,
            ),
            MoreAction::GlobalForwards => (
                ux.session_global_forwards,
                "session.more.global_forwards",
                Icon::Forward,
            ),
            MoreAction::CommandBlocks => (
                strings.terminal_mode_blocks,
                "session.more.command_blocks",
                Icon::Layers,
            ),
            MoreAction::Highlights => (
                ops.highlights_menu_entry,
                "session.more.highlights",
                Icon::Sparkle,
            ),
            MoreAction::Charset(charset) => (
                charset.label(),
                session_more_charset_selector(charset),
                Icon::Terminal,
            ),
            MoreAction::Close => (strings.session_close, "session.more.close", Icon::Close),
        }
    }

    /// The binding in force for a command of the head's "more" menu, as a person reads
    /// it, or `None` when the command has no shortcut or none is bound (R5). It names
    /// the same key the window's own action answers, like the terminal's context menu.
    fn session_more_shortcut(&self, action: MoreAction) -> Option<String> {
        let id = match action {
            MoreAction::Bar(BarControl::Reconnect) => "session.reconnect",
            MoreAction::Bar(BarControl::Ai) => "ai.toggle_panel",
            MoreAction::Bar(BarControl::Notes) => "notes.toggle_panel",
            MoreAction::Bar(BarControl::Monitor) => "monitor.toggle_panel",
            MoreAction::Bar(BarControl::Drawer) => "drawer.toggle",
            MoreAction::Find => "terminal.search",
            MoreAction::FocusMode => "view.focus",
            MoreAction::Broadcast => "broadcast.toggle",
            MoreAction::BottomDrawer => "drawer.toggle",
            MoreAction::CommandHistory => "history.open",
            MoreAction::Composer => "terminal.command_composer",
            MoreAction::Split(SplitAxis::LeftRight) => "pane.split-right",
            MoreAction::Split(SplitAxis::TopBottom) => "pane.split-down",
            MoreAction::Close => "tab.close",
            _ => return None,
        };
        self.keymap.label(id)
    }

    /// A row of the head's "more" menu or one of its submenus, with the shortcut of its
    /// command at the far end when one is bound (R5), or a check while the setting it
    /// switches is on.
    fn session_more_entry(
        &self,
        id: SessionId,
        action: MoreAction,
        enabled: bool,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let metrics = self.metrics();
        let (label, selector, icon) = self.session_more_visual(id, action);
        let checked = match action {
            MoreAction::Broadcast => self.broadcast_badge(id, true, cx).is_some(),
            MoreAction::BottomDrawer => self.bottom_drawer.open,
            MoreAction::ToggleSnippetQuickBar => self.snippet_quick_bar_open,
            MoreAction::CommandBlocks => self
                .pane_for(id)
                .is_some_and(|pane| pane.read(cx).command_blocks_on()),
            MoreAction::Charset(charset) => self
                .pane_for(id)
                .is_some_and(|pane| pane.read(cx).charset() == charset),
            _ => false,
        };
        components::menu_entry_selected(
            label,
            selector,
            Some(icon),
            enabled,
            action == MoreAction::Close,
            selected,
            metrics,
        )
        .when_some(self.session_more_shortcut(action), |entry, shortcut| {
            entry.child(
                components::menu_shortcut(SharedString::from(shortcut), metrics)
                    .debug_selector(move || format!("{selector}.shortcut")),
            )
        })
        .when(checked, |entry| {
            entry.child(
                components::menu_check(metrics).debug_selector(move || format!("{selector}.check")),
            )
        })
        .when_some(
            match action {
                MoreAction::LogStart => {
                    Some(crate::app::copy::session_logs_for(self.workspace.locale()).privacy)
                }
                MoreAction::TrzszUpload if !enabled => {
                    Some(menus_redesign_ux_for(self.workspace.locale()).transfer_disabled)
                }
                _ => None,
            },
            |entry, tip| entry.tooltip(components::tooltip(tip)),
        )
        .when(enabled, |entry| {
            entry.on_click(cx.listener(move |this, _event, window, cx| {
                this.run_session_more(id, action, window, cx);
            }))
        })
    }

    /// The words, selector and icon of a submenu row of the head's "more" menu.
    fn session_more_submenu_visual(
        &self,
        submenu: MoreSubmenu,
    ) -> (&'static str, &'static str, Icon) {
        let redesign = menus_redesign_ux_for(self.workspace.locale());
        match submenu {
            MoreSubmenu::Snippets => (
                redesign.snippets_submenu,
                "session.more.snippets_menu",
                Icon::Terminal,
            ),
            MoreSubmenu::Logs => (redesign.logs_submenu, "session.more.logs", Icon::File),
            MoreSubmenu::Split => (
                redesign.split_submenu,
                "session.more.split",
                Icon::SplitRight,
            ),
            MoreSubmenu::Transfers => (
                redesign.transfers_submenu,
                "session.more.transfers_menu",
                Icon::Transfer,
            ),
            MoreSubmenu::Display => (redesign.display_submenu, "session.more.display", Icon::Eye),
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
                BarControl::Ai => self.toggle_session_chat(cx),
                BarControl::Notes => self.toggle_notes_side_panel(cx),
                BarControl::Monitor => self.toggle_session_monitor(id, window, cx),
                BarControl::Drawer => self.toggle_bottom_drawer(cx),
            },
            MoreAction::FilesMode => self.files_toggle_focus(cx),
            MoreAction::Find => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, |pane, cx| pane.toggle_search(window, cx));
                }
            }
            MoreAction::FocusMode => self.toggle_focus_mode(window, cx),
            MoreAction::Broadcast => self.toggle_active_broadcast(window, cx),
            MoreAction::BottomDrawer => self.toggle_bottom_drawer(cx),
            MoreAction::InsertSnippet => self.open_snippet_picker_for(id, cx),
            MoreAction::Snippets => self.open_snippets(false, cx),
            MoreAction::ToggleSnippetQuickBar => self.toggle_snippet_quick_bar(cx),
            // The history fills the terminal in front, so the menu's own comes there.
            MoreAction::CommandHistory => {
                if self.workspace.layout_mut().focus_session(id) {
                    self.active = Some(id);
                    self.stop_inactive_line_senders(cx);
                }
                self.open_command_history_modal(cx);
            }
            MoreAction::Composer => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    if self.workspace.layout_mut().focus_session(id) {
                        self.active = Some(id);
                    }
                    pane.update(cx, |pane, cx| pane.toggle_composer(window, cx));
                }
            }
            MoreAction::LogStart => self.start_session_log(id, cx),
            MoreAction::LogStop => self.stop_session_log(id, cx),
            MoreAction::LogHistory => self.open_session_logs(Some(id), cx),
            MoreAction::Batch => self.open_batch_tool(cx),
            MoreAction::Split(axis) => self.split_session_pane(id, axis, cx),
            MoreAction::SplitWith(axis) => self.choose_split_of(id, axis, cx),
            MoreAction::Transfers => self.open_tool(super::shell::Tool::Transfers, cx),
            MoreAction::TrzszUpload => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    self.answer_inband(
                        id,
                        &pane,
                        crate::app::inband::InbandRequest::PickForTrzsz,
                        cx,
                    );
                }
            }
            MoreAction::Forwards(host) => {
                self.show_forwards_scope(crate::app::forwarding::ForwardScope::Host(host), cx);
            }
            MoreAction::GlobalForwards => self.open_global_forwards(window, cx),
            MoreAction::CommandBlocks => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, |pane, cx| pane.toggle_command_blocks(cx));
                }
            }
            MoreAction::Highlights => {
                self.open_custom_highlights_modal(shellune_core::HighlightScope::Global, cx);
            }
            MoreAction::Charset(charset) => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, |pane, cx| pane.set_charset(charset, cx));
                }
            }
            MoreAction::Close => self.request_close_session(id, cx),
        }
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
        let mods = keystroke.modifiers;
        if mods.platform || mods.control || mods.alt || keystroke.key == "escape" {
            return false;
        }
        let key = match keystroke.key.as_str() {
            "tab" if mods.shift => "up",
            "tab" => "down",
            key => key,
        };
        // Printable input belongs to the open menu. In particular a key
        // with no matching row must never end up in a remote prompt.
        window.prevent_default();
        if event.is_held && matches!(key, "enter" | "space") {
            return true;
        }
        let rows = self.session_more_rows(id, cx);
        // The mark is the command itself, not its place: a session that ends while the
        // menu is open cannot slide "Close" under it. A command that is gone has no mark.
        let mut cursor = self.session_more_at(&rows);
        if let Some(open) = self.session_more_submenu.open_row()
            && self.session_more_submenu.keyboard_inside()
        {
            let submenu = match rows.get(open) {
                Some(MoreRow::Submenu(submenu)) if cursor == Some(open) => *submenu,
                _ => {
                    self.session_more_submenu.close();
                    cx.notify();
                    return true;
                }
            };
            let items = self.session_more_submenu_items(id, submenu, cx);
            match self
                .session_more_submenu
                .key_where(key, items.len(), |i| items[i].1)
            {
                components::SubmenuKey::Activate(row) => {
                    match items.get(row).copied() {
                        Some((action, true)) if self.session_more_sub_cursor == Some(action) => {
                            self.run_session_more(id, action, window, cx);
                        }
                        // Another command took the marked one's place.
                        _ => {
                            self.session_more_submenu.close();
                            cx.notify();
                        }
                    }
                }
                components::SubmenuKey::Moved => {
                    self.mark_session_more_sub(&items);
                    cx.notify();
                }
                components::SubmenuKey::Back => cx.notify(),
                components::SubmenuKey::Ignored => {}
            }
            return true;
        }
        let selectable: Vec<bool> = rows.iter().map(MoreRow::selectable).collect();
        self.session_more_submenu.close();
        match key {
            "down" => cursor = components::step_menu_cursor(cursor, &selectable, 1),
            "up" => cursor = components::step_menu_cursor(cursor, &selectable, -1),
            "home" => cursor = selectable.iter().position(|row| *row),
            "end" => cursor = selectable.iter().rposition(|row| *row),
            "left" => {}
            "right" | "enter" | "space" => {
                let Some(index) = cursor else {
                    return true;
                };
                match rows.get(index).copied() {
                    Some(MoreRow::Submenu(submenu)) => {
                        let items = self.session_more_submenu_items(id, submenu, cx);
                        self.session_more_submenu.open_now(index, true);
                        self.session_more_submenu
                            .key_where("home", items.len(), |i| items[i].1);
                        self.mark_session_more_sub(&items);
                    }
                    Some(MoreRow::Action(action)) if key != "right" => {
                        self.run_session_more(id, action, window, cx);
                        return true;
                    }
                    Some(MoreRow::Font(step, true)) if key != "right" => {
                        if let Some(pane) = self.pane_for(id).cloned() {
                            pane.update(cx, |pane, cx| pane.run_font_step(step, cx));
                        }
                    }
                    _ => {}
                }
            }
            letter if letter.chars().count() == 1 && !event.is_held => {
                let first = letter.to_lowercase();
                let start = cursor.map_or(0, |i| i + 1);
                if let Some(index) = (0..rows.len())
                    .map(|i| (i + start) % rows.len())
                    .find(|&i| {
                        let label = match rows[i] {
                            MoreRow::Action(action) => self.session_more_visual(id, action).0,
                            MoreRow::Submenu(submenu) => {
                                self.session_more_submenu_visual(submenu).0
                            }
                            _ => return false,
                        };
                        label.to_lowercase().starts_with(&first)
                    })
                {
                    cursor = Some(index);
                }
            }
            _ => {}
        }
        self.session_more_cursor = cursor.map(|index| rows[index]);
        if let Some(cursor) = cursor {
            // The three font steps are one line of the menu.
            let steps = rows[..=cursor]
                .iter()
                .filter(|row| matches!(row, MoreRow::Font(..)))
                .count();
            self.session_more_scroll.scroll_to_item(if cursor == 0 {
                0
            } else {
                SESSION_MORE_HEADER_ITEMS + cursor - steps.saturating_sub(1)
            });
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

    fn session_more_header(&self, session: &Session) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let id = session.id();
        let target = self.target_of(session);
        let label = self.tab_trusted_title(id);
        let status = crate::app::workspace::SessionStatus::of(session);
        let state = self.session_display_state(session, locale);
        let pane = self
            .workspace
            .tab_of_session(id)
            .and_then(|id| self.workspace.layout().tab(id))
            .filter(|tab| tab.pane_count() > 1)
            .and_then(|tab| {
                tab.leaves()
                    .iter()
                    .position(|leaf| leaf.session() == Some(id))
            })
            .map(|index| {
                crate::app::copy::fill(
                    menus_redesign_ux_for(locale).pane_number,
                    &[("index", &(index + 1).to_string())],
                )
            });
        let title = if let Some(pane) = pane {
            format!("{pane} · {label}")
        } else {
            label.clone()
        };
        let hint = if target == label {
            title.clone()
        } else {
            format!("{title}\n{target}")
        };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .min_w_0()
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::NARROW))
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "session.more.header".to_owned())
            .child(
                div()
                    .id("session.more.identity")
                    .tooltip(components::tooltip(hint))
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .min_w_0()
                    .child(components::status_dot(status.tone(), metrics))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(|| "session.more.title".to_owned())
                            .child(components::line_text(title)),
                    )
                    .child(
                        div()
                            .max_w(gpui::relative(0.42))
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(components::line_text(state)),
                    ),
            )
            .when(!target.is_empty() && target != label, |header| {
                header.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "session.more.target".to_owned())
                        .child(components::line_text(target)),
                )
            })
    }

    /// The menu of the session on the head (ADR-6).
    pub(super) fn session_more_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (id, position) = self.session_more?;
        let session = self.workspace.session(id)?;
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let rows = self.session_more_rows(id, cx);
        let cursor = self
            .session_more_at(&rows)
            .filter(|_| !self.session_more_submenu.keyboard_inside());
        let mut menu = menu_card("session.more.menu", metrics)
            .w(metrics.scale(SESSION_MORE_WIDTH))
            .child(self.session_more_header(session))
            .child(menu_divider(metrics));
        let above = position.y > viewport.height / 2.0;
        let corner = if above {
            gpui::Corner::BottomRight
        } else {
            gpui::Corner::TopRight
        };
        let gap = metrics.hit_target() / 2.0 + metrics.space(spacing::HAIRLINE);
        let anchor = gpui::point(
            position.x + metrics.hit_target() / 2.0,
            if above {
                position.y - gap
            } else {
                position.y + gap
            },
        );
        for (index, row) in rows.iter().copied().enumerate() {
            match row {
                MoreRow::Divider => menu = menu.child(menu_divider(metrics)),
                MoreRow::Font(first, _) => {
                    // The steps are drawn by the pane as one line.
                    if first != FontStep::Decrease {
                        continue;
                    }
                    let highlight = cursor.and_then(|at| match rows.get(at) {
                        Some(MoreRow::Font(step, _)) => Some(*step),
                        _ => None,
                    });
                    if let Some(pane) = self.pane_for(id).cloned() {
                        let row = pane.update(cx, |pane, cx| pane.font_row(metrics, highlight, cx));
                        menu = menu.child(
                            div()
                                .id("session.more.font")
                                .flex_none()
                                .on_hover(self.session_more_hover(index, false, cx))
                                .child(row),
                        );
                    }
                }
                MoreRow::Action(action) => {
                    menu = menu.child(
                        self.session_more_entry(id, action, true, cursor == Some(index), cx)
                            .on_hover(self.session_more_hover(index, false, cx)),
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
                            .anchor(corner)
                            .position(anchor)
                            .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                            .child(
                                div().occlude().child(
                                    menu.id("session.more.scroll")
                                        .track_scroll(&self.session_more_scroll)
                                        .max_w(viewport.width - metrics.scale(spacing::TIGHT) * 2.0)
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
            MoreSubmenu::Snippets => "session.more.snippets_menu.menu",
            MoreSubmenu::Logs => "session.more.logs.menu",
            MoreSubmenu::Split => "session.more.split.menu",
            MoreSubmenu::Transfers => "session.more.transfers_menu.menu",
            MoreSubmenu::Display => "session.more.display.menu",
        };
        let mut panel = components::submenu_card(card, metrics)
            .id(card)
            .max_w(viewport.width - metrics.scale(spacing::TIGHT) * 2.0)
            .max_h(viewport.height - metrics.scale(spacing::BASE))
            .overflow_y_scroll()
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.session_more_submenu.hover_submenu();
                    cx.notify();
                }
            }));
        let items = self.session_more_submenu_items(id, submenu, cx);
        for (row, (action, enabled)) in items.into_iter().enumerate() {
            let selected = self.session_more_submenu.highlight() == Some(row)
                && self.session_more_sub_cursor == Some(action);
            panel = panel.child(self.session_more_entry(id, action, enabled, selected, cx));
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
            BarControl::Ai => (
                crate::app::copy::ai_for(self.workspace.locale()).panel_title,
                "session.more.ai",
                Icon::Sparkle,
            ),
            BarControl::Notes => (
                crate::app::copy::notes_for(self.workspace.locale()).title,
                "session.more.notes",
                Icon::File,
            ),
            BarControl::Monitor => (
                crate::app::copy::monitor_ux::monitor_ux_for(self.workspace.locale())
                    .menu_open_monitor,
                "session.more.monitor",
                Icon::Monitor,
            ),
            BarControl::Drawer => (
                crate::app::copy::workbench_ux::workbench_ux_for(self.workspace.locale())
                    .drawer_title,
                "session.more.bottom_drawer",
                Icon::Layers,
            ),
        }
    }

    /// The right-click handler of a session row.
    pub(super) fn session_row_menu_listener(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            this.remember_exact_focus(window, cx);
            this.open_session_menu(id, event.position, window, cx);
        })
    }
}

/// The mouse button a row's menu opens with.
pub(super) const MENU_BUTTON: MouseButton = MouseButton::Right;

/// One row of the head's "more" menu, as the keyboard walks it (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MoreRow {
    /// The hairline between groups.
    Divider,
    /// A command.
    Action(MoreAction),
    /// One step of the pane's font row, with whether it can be activated.
    Font(FontStep, bool),
    /// A row that opens a submenu.
    Submenu(MoreSubmenu),
}

impl MoreRow {
    /// Whether the keyboard stops on the row.
    fn selectable(&self) -> bool {
        match self {
            Self::Divider => false,
            Self::Font(_, enabled) => *enabled,
            Self::Action(_) | Self::Submenu(_) => true,
        }
    }
}

/// The submenus of the head's "more" menu (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MoreSubmenu {
    /// Saved commands: insert, manage, the bar of favorites.
    Snippets,
    /// The session's log: start or stop, browse.
    Logs,
    /// The ways to split the pane of a session without a terminal's right-click menu.
    Split,
    /// File transfers and port forwards.
    Transfers,
    /// How the terminal draws its text.
    Display,
}

/// A command of the head's "more" menu or one of its submenus (ADR-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MoreAction {
    Bar(BarControl),
    FilesMode,
    Find,
    FocusMode,
    Broadcast,
    BottomDrawer,
    InsertSnippet,
    Snippets,
    ToggleSnippetQuickBar,
    CommandHistory,
    /// Toggle the terminal pane's command composer (R2).
    Composer,
    LogStart,
    LogStop,
    LogHistory,
    Batch,
    /// Opens the same target beside the pane.
    Split(SplitAxis),
    /// Asks what opens beside the pane.
    SplitWith(SplitAxis),
    Transfers,
    TrzszUpload,
    Forwards(HostId),
    GlobalForwards,
    CommandBlocks,
    Highlights,
    /// Switch this terminal session's character encoding (R2).
    Charset(TerminalCharset),
    Close,
}

/// Stable selector of one encoding row in the session more menu (R2).
fn session_more_charset_selector(charset: TerminalCharset) -> &'static str {
    match charset {
        TerminalCharset::Utf8 => "session.more.charset.utf8",
        TerminalCharset::Gb18030 => "session.more.charset.gb18030",
        TerminalCharset::Gbk => "session.more.charset.gbk",
        TerminalCharset::Big5 => "session.more.charset.big5",
        TerminalCharset::ShiftJis => "session.more.charset.shift_jis",
        TerminalCharset::Latin1 => "session.more.charset.latin1",
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    /// Show the menu at the end of the session bar without running a command.
    pub fn capture_open_session_more(
        &mut self,
        split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let id = self
            .active
            .ok_or_else(|| "no session on screen to open its more menu for".to_owned())?;
        let corner = window.viewport_size();
        let inset = self.metrics().hit_target() / 2.0 + self.metrics().space(spacing::HAIRLINE);
        self.open_session_more(
            id,
            gpui::point(corner.width - inset, corner.height - inset),
            window,
            cx,
        );
        if split {
            let row = self
                .session_more_rows(id, cx)
                .iter()
                .position(|row| *row == MoreRow::Submenu(MoreSubmenu::Split))
                .ok_or_else(|| "the split control is missing".to_owned())?;
            let split = MoreSubmenu::Split;
            self.session_more_cursor = Some(MoreRow::Submenu(split));
            self.session_more_submenu.open_now(row, true);
            let items = self.session_more_submenu_items(id, split, cx);
            self.mark_session_more_sub(&items);
        }
        Ok(())
    }
}
