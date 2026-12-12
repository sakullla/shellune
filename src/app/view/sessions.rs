//! Managing the session records listed on the local shells and sessions pages.
//!
//! A tab that is closed leaves its session behind as a record ("closed"), so the list
//! says what ran. Without a way to act on those records the list only grows; this is
//! where a record is opened, reopened, closed or removed, from the row's own buttons
//! or from its context menu, and where every closed record is cleared at once.

use gpui::prelude::*;
use gpui::{Context, Div, MouseButton, Pixels, Point, SharedString, Window, div, px};
use shellune_core::{Session, SessionId, SessionKind, SessionState, SplitAxis};

use super::ShelluneView;
use super::overlays::clamp_menu;
use super::shell::BarControl;
use crate::app::components;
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
        // The terminal keeps the keyboard, as it does for the tab menu: Escape is bound
        // where the shell answers it, and the menu takes no keys of its own (R5).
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
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// The menu of the session on the head.
    pub(super) fn session_more_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (id, position) = self.session_more?;
        let session = self.workspace.session(id)?;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = crate::app::copy::ux();
        let viewport = window.viewport_size();
        let closed = matches!(session.state(), SessionState::Closed);
        let forward_host = match session.kind() {
            SessionKind::Remote { host } if self.book.host(*host).is_some() => Some(*host),
            _ => None,
        };
        let tab = self.workspace.tab_of_session(id);
        let tab_count = self.workspace.layout().tabs().len();
        let tab_index = tab.and_then(|tab_id| {
            self.workspace
                .layout()
                .tabs()
                .iter()
                .position(|candidate| candidate.id() == tab_id)
        });
        let more_than_one = tab_count > 1;
        let has_right = tab_index.is_some_and(|index| index + 1 < tab_count);

        let mut menu = menu_card("session.more.menu", metrics);
        // What a narrow bar had no room for comes first, followed by a single compact
        // split row (split right / split down) so the bottom bar stays uncluttered while
        // every action stays one click away without pushing the menu into scrolling (R3, R9).
        let hidden: Vec<BarControl> = self
            .session_bar_hidden(id, cx)
            .into_iter()
            .filter(|control| *control != BarControl::Close)
            .collect();
        let has_terminal = self.pane_for(id).is_some() || self.desktop_for(id).is_some();
        let show_split_row = has_terminal && self.workspace.layout().active_pane().is_some();
        let detach_pane = tab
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
        for control in &hidden {
            menu = menu.child(self.session_more_bar_entry(id, *control, cx));
            // The bar's files switch carries the focus/dock segment too: left off a
            // narrow bar, the switch is offered here whole, that segment included.
            if *control == BarControl::Files
                && let Some(entry) = self.session_more_files_mode_entry(id, cx)
            {
                menu = menu.child(entry);
            }
        }
        if show_split_row {
            let hover = theme::swatch(palette::SURFACE_HOVER);
            let fg = theme::swatch(palette::TEXT_PRIMARY);
            let split_button = |selector: &'static str, icon_kind: Icon, label: &'static str| {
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
                    .hover(move |style| style.bg(hover))
                    .child(crate::app::icons::icon(
                        icon_kind,
                        metrics.small_icon_size(),
                        fg,
                    ))
                    .child(label)
            };
            menu = menu
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .child(
                            split_button(
                                "session.more.split_right",
                                Icon::SplitRight,
                                strings.pane_split_right,
                            )
                            .on_click(cx.listener(
                                |this, _event, window, cx| {
                                    this.close_session_more(window, cx);
                                    this.split_active(SplitAxis::LeftRight, window, cx);
                                },
                            )),
                        )
                        .child(
                            split_button(
                                "session.more.split_down",
                                Icon::SplitDown,
                                strings.pane_split_down,
                            )
                            .on_click(cx.listener(
                                |this, _event, window, cx| {
                                    this.close_session_more(window, cx);
                                    this.split_active(SplitAxis::TopBottom, window, cx);
                                },
                            )),
                        ),
                )
                .child(
                    menu_entry(
                        ux.pane_split_right_with,
                        "session.more.split_right_with",
                        Some(Icon::SplitRight),
                        true,
                        false,
                        metrics,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_session_more(window, cx);
                        let _ = this.workspace.layout_mut().focus_session(id);
                        this.open_launcher_for(super::LauncherTarget::SplitRight, window, cx);
                    })),
                )
                .child(
                    menu_entry(
                        ux.pane_split_down_with,
                        "session.more.split_down_with",
                        Some(Icon::SplitDown),
                        true,
                        false,
                        metrics,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_session_more(window, cx);
                        let _ = this.workspace.layout_mut().focus_session(id);
                        this.open_launcher_for(super::LauncherTarget::SplitDown, window, cx);
                    })),
                );
        }
        if let Some(pane_id) = detach_pane {
            menu = menu.child(
                menu_entry(
                    ux.pane_detach_to_tab,
                    "session.more.detach_pane",
                    Some(Icon::Maximize),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.detach_pane_to_tab(pane_id, window, cx);
                })),
            );
        }
        if !hidden.is_empty() || show_split_row || detach_pane.is_some() {
            menu = menu.child(menu_divider(metrics));
        }
        // The terminal's own tools - its size, the presentation, copy and the font size
        // - are here rather than on the bar, which keeps only files, split, search and
        // this menu (ADR-7). Only the pane that carries this bar offers them.
        if self.bar_session() == Some(id)
            && let Some(pane) = self.pane_for(id).cloned()
        {
            let weak = cx.entity().downgrade();
            let closer = crate::app::terminal::MenuCloser::Window(std::rc::Rc::new(
                move |window: &mut Window, app: &mut gpui::App| {
                    let _ = weak.update(app, |view, cx| view.close_session_more(window, cx));
                },
            ));
            let entries = pane.update(cx, |pane, cx| pane.tool_entries(metrics, closer, cx));
            menu = menu.children(entries).child(menu_divider(metrics));
        }
        if !closed {
            menu = menu.child(
                menu_entry(
                    strings.tab_menu_duplicate,
                    "session.more.duplicate",
                    Some(Icon::Copy),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.duplicate_session(id, window, cx);
                })),
            );
        }
        if let Some(tab) = tab {
            menu = menu
                .child(
                    menu_entry(
                        strings.tab_menu_rename,
                        "session.more.rename",
                        Some(Icon::Pencil),
                        true,
                        false,
                        metrics,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_session_more(window, cx);
                        this.open_tab_rename(tab, window, cx);
                    })),
                )
                .child(self.tab_accent_choices(tab, super::AccentRow::SessionMore, cx));
        }
        menu = menu.child(menu_divider(metrics));
        if let Some(host) = forward_host {
            menu = menu.child(
                menu_entry(
                    ux.session_forwards,
                    "session.more.forwards",
                    Some(Icon::Forward),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.show_forwards_scope(crate::app::forwarding::ForwardScope::Host(host), cx);
                })),
            );
        }
        menu = menu
            .child(
                menu_entry(
                    ux.session_global_forwards,
                    "session.more.global_forwards",
                    Some(Icon::Forward),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.open_global_forwards(window, cx);
                })),
            )
            .child(
                menu_entry(
                    strings.nav_transfers,
                    "session.more.transfers",
                    Some(Icon::Transfer),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.open_tool(super::shell::Tool::Transfers, cx);
                })),
            )
            .child(
                menu_entry(
                    ux.terminal_snippets_menu,
                    "session.more.snippets",
                    Some(Icon::Play),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.open_snippets(false, cx);
                })),
            )
            .child(
                menu_entry(
                    ux.hosts_batch_open,
                    "session.more.batch",
                    Some(Icon::Layers),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.open_batch_tool(cx);
                })),
            )
            .child(menu_divider(metrics));
        if !closed {
            menu = menu.child(
                menu_entry(
                    strings.session_menu_close,
                    "session.more.close",
                    Some(Icon::Close),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.request_close_session(id, cx);
                })),
            );
        }
        if more_than_one {
            menu = menu.child(
                menu_entry(
                    strings.tab_menu_close_others,
                    "session.more.close_others",
                    Some(Icon::Layers),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.close_other_tabs(id, cx);
                })),
            );
        }
        if has_right {
            menu = menu.child(
                menu_entry(
                    strings.tab_menu_close_right,
                    "session.more.close_right",
                    Some(Icon::ArrowRight),
                    true,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.close_tabs_after(id, cx);
                })),
            );
        }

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
                                    // With the terminal's tools in it, the menu can be
                                    // taller than a small window at 200%: it scrolls
                                    // rather than running past the window's edge.
                                    menu.id("session.more.scroll")
                                        .max_h(viewport.height - metrics.scale(spacing::BASE))
                                        .overflow_y_scroll(),
                                ),
                            ),
                    ),
            ),
        )
    }
    /// The menu's entry for the focus/dock segment of the files switch, when the bar
    /// would draw one: the session's files are open in a window with room to dock
    /// (R9, R14). It says what the press gives, as the segment does.
    fn session_more_files_mode_entry(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if !self.files.is_open(id) || !self.files_dock_capable() {
            return None;
        }
        let strings = self.strings();
        let (label, selector, icon) = if self.files_focused() {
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
        };
        Some(
            menu_entry(label, selector, Some(icon), true, false, self.metrics()).on_click(
                cx.listener(move |this, _event, window, cx| {
                    this.close_session_more(window, cx);
                    this.files_toggle_focus(cx);
                }),
            ),
        )
    }

    /// The menu's entry for a control of the bar that the bar had no room for.
    fn session_more_bar_entry(
        &self,
        id: SessionId,
        control: BarControl,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let files_open = self.files.is_open(id);
        let (label, selector, icon) = match control {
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
        };
        menu_entry(label, selector, Some(icon), true, false, metrics).on_click(cx.listener(
            move |this, _event, window, cx| {
                this.close_session_more(window, cx);
                match control {
                    BarControl::Reconnect => this.reconnect_session(id, cx),
                    BarControl::SaveHost => this.save_quick_host(id, cx),
                    BarControl::Close => this.request_close_session(id, cx),
                    BarControl::Files => {
                        let open = this.files.is_open(id);
                        this.toggle_files(id, cx);
                        if open {
                            this.reclaim_focus(window, cx);
                        }
                    }
                    BarControl::Snippets => this.open_snippet_picker_for(id, cx),
                    BarControl::Notes => this.toggle_notes_side_panel(cx),
                    BarControl::Ai => this.toggle_ai_side_panel(cx),
                }
            },
        ))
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
