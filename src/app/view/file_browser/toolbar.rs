//! The two rows above a file list (R5, ADR-6): one row of commands shared by both
//! columns, and one path row per column.
//!
//! The command row also stands inside the bottom drawer's header, and in a dock as
//! narrow as 260. What it has no room for moves to the "⋯" menu, which reads
//! [`BarFit`] to offer exactly what the row left out.
use super::list::ROW_COMMANDS_MAX;
use super::*;
use crate::app::view::drawer::icon_tab;
use gpui::Pixels;
use std::cell::Cell;

/// Room kept for the names of the two tools that share one dock column, before scaling.
const DOCK_TABS_ROOM: f32 = 216.0;
/// The same for a column too narrow to name them.
const DOCK_ICONS_ROOM: f32 = 84.0;
/// Room kept for the labelled way back to the terminal, before scaling.
const BACK_ROOM: f32 = 96.0;
/// The most a column's source name takes of its path row.
const SOURCE_NAME_SHARE: f32 = 0.3;

/// How the switch between this computer and the server is drawn. Showing both, and where
/// the panel stands, are in the "⋯" menu at every width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app::view) enum SwitchFace {
    /// One button that shows the other source.
    #[default]
    Toggle,
    /// Two segments, each an icon with its name in a tooltip.
    Icons,
    /// Two segments with their names.
    Words,
}

/// What the command row found room for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app::view) struct BarFit {
    switch: SwitchFace,
    upload_words: bool,
    /// Whether the follow-CWD toggle fits directly in the single-row top bar (R8).
    /// When the bar is ultra-narrow (< ~440px), it falls back cleanly to the path row.
    follow_in_bar: bool,
    /// Close applies here but did not fit, so the menu carries it.
    pub(in crate::app::view) close_folded: bool,
}

/// The widths [`BarFit::of`] chooses by.
struct BarNeeds {
    /// What is always drawn, with the switch as one button.
    fixed: Pixels,
    /// One more icon button and the gap before it.
    icon: Pixels,
    switch_icons: Pixels,
    switch_words: Pixels,
    upload_words: Pixels,
    follow: bool,
    close: bool,
}

impl BarFit {
    fn of(room: Pixels, needs: &BarNeeds) -> Self {
        let mut used = needs.fixed;
        let mut take = |extra: Pixels| {
            let fits = used + extra <= room;
            if fits {
                used += extra;
            }
            fits
        };
        let close_folded = needs.close && !take(needs.icon);
        let follow_in_bar = needs.follow && take(needs.icon);
        let switch = if !take(needs.switch_icons) {
            SwitchFace::Toggle
        } else if take(needs.switch_words - needs.switch_icons) {
            SwitchFace::Words
        } else {
            SwitchFace::Icons
        };
        Self {
            switch,
            upload_words: switch == SwitchFace::Words && take(needs.upload_words),
            follow_in_bar,
            close_folded,
        }
    }
}

/// What the two rows remember between frames.
pub(in crate::app::view) struct BarState {
    /// Sessions whose filter the user unfolded.
    pub(in crate::app::view) filter_open: std::collections::HashSet<SessionId>,
    pub(in crate::app::view) filter_focus: FocusHandle,
    pub(in crate::app::view) more_focus: FocusHandle,
    /// The commands of the keyboard's row, for this computer's column and the server's.
    row_focus: [[FocusHandle; ROW_COMMANDS_MAX]; 2],
    pub(in crate::app::view) fit: Cell<BarFit>,
    /// The drawer is too low for the head of the columns: its sorting is in the "⋯" menu.
    pub(in crate::app::view) head_folded: Cell<bool>,
    /// The column that last held the keyboard: in the dual layout the shared row acts on it.
    column: Cell<Option<(SessionId, FileSource)>>,
    /// The column whose control, menu or question has the keyboard, as of the last frame.
    held: Option<(SessionId, FileSource)>,
    /// The handle `held` was read from.
    held_by: Option<FocusHandle>,
    /// The session whose lost connection took the file view, while an automatic
    /// reconnect keeps the keyboard out of its terminal.
    pub(in crate::app::view) parked: Option<SessionId>,
    /// Whether the keyboard was left on the drawer's files page rather than on the window.
    parked_in_drawer: bool,
    /// The user asked for the session back: the next frame takes the keyboard off the
    /// drawer it was left on, so that the new terminal can have it.
    leave_drawer: bool,
    /// The session whose files were drawn last.
    drawn: Cell<Option<SessionId>>,
    /// Where the "⋯" button was drawn, so the keyboard opens its menu in the same place.
    more_at: Rc<Cell<gpui::Point<Pixels>>>,
}

impl BarState {
    pub(in crate::app::view) fn new(cx: &mut Context<ShelluneView>) -> Self {
        Self {
            filter_open: std::collections::HashSet::new(),
            filter_focus: cx.focus_handle(),
            more_focus: cx.focus_handle(),
            row_focus: std::array::from_fn(|_| std::array::from_fn(|_| cx.focus_handle())),
            fit: Cell::default(),
            head_folded: Cell::default(),
            column: Cell::default(),
            held: None,
            held_by: None,
            parked: None,
            parked_in_drawer: false,
            leave_drawer: false,
            drawn: Cell::default(),
            more_at: Rc::default(),
        }
    }

    pub(in crate::app::view) fn row_focus(&self, source: FileSource, slot: usize) -> &FocusHandle {
        &self.row_focus[usize::from(source == FileSource::Remote)][slot]
    }
}

/// The room a compact button with an icon and `label` takes.
pub(in crate::app::view) fn compact_button_room(label: &str, metrics: Metrics) -> Pixels {
    components::compact_label_reserved_width(label, metrics)
        + metrics.small_icon_size()
        + metrics.space(spacing::NARROW)
}

impl ShelluneView {
    /// The columns on screen, in reading order.
    pub(in crate::app::view) fn files_sources_drawn(&self, id: SessionId) -> Vec<FileSource> {
        if self.files_side_by_side() {
            vec![FileSource::Local, FileSource::Remote]
        } else {
            vec![self.files.shown(id).unwrap_or(FileSource::Remote)]
        }
    }

    /// The column the shared row acts on.
    pub(in crate::app::view) fn files_active_column(&self, id: SessionId) -> FileSource {
        let drawn = self.files_sources_drawn(id);
        self.files_bar
            .column
            .get()
            .filter(|(session, source)| *session == id && drawn.contains(source))
            .map(|(_, source)| source)
            .or_else(|| self.files.shown(id).filter(|source| drawn.contains(source)))
            .unwrap_or(FileSource::Remote)
    }

    /// Remembers which column holds the keyboard. Pressing the shared row takes the
    /// keyboard out of the columns, so the last one is what its commands mean.
    pub(super) fn files_note_column(&self, id: SessionId, window: &Window, cx: &gpui::App) {
        self.files_bar.drawn.set(Some(id));
        for source in [FileSource::Local, FileSource::Remote] {
            if self.files_panel_focus(source).contains_focused(window, cx) {
                self.files_bar.column.set(Some((id, source)));
            }
        }
    }

    /// Notes, before a frame is built, whether the file view holds the keyboard.
    ///
    /// Any of its controls can be missing from the coming frame: a row scrolled or
    /// filtered away, a folder read again, a button that no longer applies. By the time
    /// the window reports the loss, nothing says where the keyboard was.
    pub(in crate::app::view) fn files_note_keyboard(&mut self, window: &Window, cx: &gpui::App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        // Read from the last frame: the session may have lost its files since.
        let held = self.files_bar.drawn.get().and_then(|id| {
            if let Some(menu) = &self.files_menu
                && menu.focus == focused
            {
                return Some((id, menu.source));
            }
            let column = [FileSource::Local, FileSource::Remote]
                .into_iter()
                .find(|source| self.files_panel_focus(*source).contains(&focused, window));
            // In the drawer the command row stands outside the file view's own box.
            let bar = [
                &self.files_toolbar_upload_focus,
                &self.files_toolbar_download_focus,
                &self.files_follow_focus,
                &self.files_bar.filter_focus,
                &self.files_bar.more_focus,
            ];
            let held = column.is_some()
                || self.files_container_focus.contains(&focused, window)
                || bar.contains(&&focused);
            held.then(|| (id, column.unwrap_or_else(|| self.files_active_column(id))))
        });
        // A menu that just closed still has the focus here and is no longer in the view,
        // so what was noted of the same handle stays.
        if held.is_some() || self.files_bar.held_by.as_ref() != Some(&focused) {
            self.files_bar.held = held;
            self.files_bar.held_by = held.map(|_| focused);
        }
    }

    /// Keeps the keyboard in the file view when the control that had it is gone, and
    /// answers whether it did. Left to the page, the keyboard would go to the terminal,
    /// and keys meant for the list would be typed into the shell.
    pub(in crate::app::view) fn files_keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, source)) = self.files_bar.held.take() else {
            return false;
        };
        if self.active != Some(id) || self.palette.is_some() || self.has_blocking_modal(cx) {
            return false;
        }
        let container = &self.files_container_focus;
        let handle = if self.root_focus.contains(container, window) {
            [source, self.files_active_column(id)]
                .into_iter()
                .map(|source| self.files_panel_focus(source))
                .find(|panel| container.contains(panel, window))
                .unwrap_or(container)
        } else if self.files.is_open(id) && self.shows_terminal(self.workspace.destination()) {
            // Another tool of the dock is in front of the view.
            &self.root_focus
        } else if self.files.can_browse(id) {
            // The view was closed or left, so the page decides.
            return false;
        } else if self.files_session_over(id) && !self.auto_reconnects.contains_key(&id) {
            // An ended terminal types nothing, and Enter and Tab there are the way back.
            return false;
        } else {
            // The connection took the view with it, and the terminal may come back live.
            self.files_bar.parked = Some(id);
            self.files_bar.parked_in_drawer =
                self.files_hosted_in_bottom_drawer() && self.bottom_drawer_drawn();
            if self.files_bar.parked_in_drawer {
                &self.bottom_drawer_focus
            } else {
                &self.root_focus
            }
        }
        .clone();
        window.focus(&handle);
        cx.notify();
        true
    }

    fn files_session_over(&self, id: SessionId) -> bool {
        self.workspace
            .status(id)
            .is_some_and(|status| status.phase() == crate::app::workspace::SessionPhase::Ended)
    }

    /// Reconnecting `id` by hand is asking for its terminal, wherever the lost connection
    /// left the keyboard.
    pub(in crate::app::view) fn files_unpark(&mut self, id: SessionId) {
        if self
            .files_bar
            .parked
            .take_if(|parked| *parked == id)
            .is_some()
        {
            self.files_bar.leave_drawer = self.files_bar.parked_in_drawer;
        }
    }

    /// Once no automatic reconnect is left for the session the keyboard was parked for,
    /// its ended terminal takes the keys, unless the user has moved them since.
    pub(in crate::app::view) fn files_settle_parked(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.files_bar.leave_drawer)
            && self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Files)
            && self.bottom_drawer_focus.is_focused(window)
        {
            window.focus(&self.root_focus);
        }
        let Some(id) = self.files_bar.parked else {
            return;
        };
        // A drawer opened since, or turned to another page, is where the user went: only
        // the very place the keyboard was left at counts as untouched.
        let left_there = if self.files_bar.parked_in_drawer {
            self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Files)
                && self.bottom_drawer_focus.is_focused(window)
        } else {
            self.root_focus.is_focused(window)
        };
        // Read from the tab: a reconnect takes the pane, and `active` with it, for a while.
        let untouched = self.workspace.layout().active_session() == Some(id) && left_there;
        if untouched && self.auto_reconnects.contains_key(&id) {
            return;
        }
        self.files_bar.parked = None;
        if untouched && self.files_session_over(id) {
            self.banner_focus_terminal(id, window, cx);
        }
    }

    /// Unfolds the filter of the columns on screen and puts the keyboard in it; a second
    /// press folds an empty one. A filter that narrows a list cannot be folded away.
    pub(in crate::app::view) fn files_toggle_filter(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.files_active_column(id);
        let source = if self.files_filter_available(id, active) {
            active
        } else {
            self.files_sources_drawn(id)
                .into_iter()
                .find(|source| self.files_filter_available(id, *source))
                .unwrap_or(active)
        };
        if self.files_filter_expanded(id)
            && !self.files_filter_active(id)
            && self.files.search(id).is_none()
        {
            self.files_bar.filter_open.remove(&id);
            window.focus(self.files_panel_focus(source));
        } else {
            self.files_bar.filter_open.insert(id);
            self.files_focus_stop(source, FilesStop::Filter, window, cx);
        }
        cx.notify();
    }

    /// The shared row's upload. Its question belongs to the server's column, so that
    /// column comes on screen when only this computer's is.
    pub(in crate::app::view) fn files_bar_upload(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if !self.files_side_by_side() {
            self.files.show(id, FileSource::Remote);
        }
        self.files_ask_upload(id, cx);
    }

    /// Closes the file view and gives the keyboard back to the terminal.
    pub(in crate::app::view) fn files_bar_close(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files.is_open(id) {
            self.toggle_files(id, cx);
            self.reclaim_focus(window, cx);
        }
    }

    /// Opens the "⋯" menu for the active column.
    pub(in crate::app::view) fn files_open_more(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let source = self.files_active_column(id);
        let position = self.files_bar.more_at.get();
        self.open_files_toolbar_menu(id, source, position, cx);
    }

    /// Whether the server's column has stated why it has no listing.
    pub(in crate::app::view) fn files_remote_failed(&self, id: SessionId) -> bool {
        self.files
            .browser(id)
            .is_some_and(|browser| browser.state().failure().is_some())
    }

    fn files_bar_needs(&self, id: SessionId, close: bool, extra: Pixels) -> BarNeeds {
        let metrics = self.metrics();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let strings = self.strings();
        let icon = metrics.hit_target() + metrics.space(spacing::HAIRLINE);
        let track = metrics.space(spacing::HALF) * 3.0 + px(components::HAIRLINE_WIDTH) * 2.0;
        let segment = |label: &str| components::segment_reserved_width(label, metrics);
        // The switch, upload and the menu, then download and the filter where they apply.
        let mut buttons = 3.0;
        if self.files_remote_failed(id) {
            buttons += 1.0;
        }
        if self.files_can_filter(id) {
            buttons += 1.0;
        }
        BarNeeds {
            fixed: extra + icon * buttons,
            icon,
            switch_icons: track + (segment("") + metrics.small_icon_size()) * 2.0 - icon,
            switch_words: track + segment(words.local_source) + segment(strings.files_show_remote)
                - icon,
            upload_words: compact_button_room(strings.transfers_upload, metrics)
                - metrics.hit_target(),
            follow: !self.files_failed_for_want_of_sftp(id),
            close,
        }
    }

    /// The width the drawer keeps for this row with every command named.
    pub(in crate::app::view) fn files_drawer_bar_room(&self, id: SessionId) -> Pixels {
        let needs = self.files_bar_needs(id, false, px(0.0));
        needs.fixed
            + needs.switch_words
            + needs.upload_words
            + if needs.follow { needs.icon } else { px(0.0) }
    }

    /// An icon of the command row. Enter and Space are answered by [`Self::files_key`],
    /// so the click a focused button also makes of them is not a second press.
    fn files_bar_icon(
        &self,
        id: &'static str,
        icon: Icon,
        tip: impl Into<String>,
        selected: bool,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.bar_icon(id, icon, tip.into(), selected)
            .size(self.metrics().hit_target())
            .flex_none()
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    if !event.is_keyboard() {
                        click(view, window, cx);
                    }
                }),
            )
    }

    fn files_source_switch(
        &self,
        id: SessionId,
        face: SwitchFace,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let wide = self.files_side_by_side();
        let shown = self.files.shown(id).unwrap_or(FileSource::Remote);
        if face == SwitchFace::Toggle {
            // Both are on screen: there is no other one to show.
            if wide {
                return None;
            }
            let (key, icon, tip, other) = match shown {
                FileSource::Remote => (
                    "files.show.local",
                    Icon::Server,
                    words.show_local,
                    FileSource::Local,
                ),
                FileSource::Local => (
                    "files.show.remote",
                    Icon::Monitor,
                    words.show_remote,
                    FileSource::Remote,
                ),
            };
            return Some(
                self.files_bar_icon(key, icon, tip, false, cx, move |view, _, cx| {
                    view.files_show(id, other, cx);
                })
                .into_any_element(),
            );
        }
        // The host and its address are the server side's tooltip, not a row of their own.
        let named = |source| {
            self.files
                .browser_in(id, source)
                .map(|browser| (browser.host().to_owned(), browser.target().to_owned()))
        };
        let local_tip = named(FileSource::Local).map_or_else(
            || copy::ux().files_this_computer.to_owned(),
            |(host, _)| format!("{}\n{host}", copy::ux().files_this_computer),
        );
        let remote_tip = named(FileSource::Remote).map_or_else(
            || strings.files_show_remote.to_owned(),
            |(host, target)| format!("{host}\n{target}"),
        );
        let segment = |label: &'static str, icon: Icon, selected: bool| {
            if face == SwitchFace::Words {
                components::page_tab(label, selected, metrics)
            } else {
                icon_tab(icon, "", selected, metrics)
            }
        };
        // With both columns on screen neither is chosen, and either one brings back a
        // single column.
        let switch = components::page_tabs(metrics)
            .child(
                segment(
                    words.local_source,
                    Icon::Monitor,
                    !wide && shown == FileSource::Local,
                )
                .id("files.show.local")
                .debug_selector(|| "files.show.local".to_owned())
                .tooltip(components::tooltip(local_tip))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.files_show(id, FileSource::Local, cx);
                })),
            )
            .child(
                segment(
                    strings.files_show_remote,
                    Icon::Server,
                    !wide && shown == FileSource::Remote,
                )
                .id("files.show.remote")
                .debug_selector(|| "files.show.remote".to_owned())
                .tooltip(components::tooltip(remote_tip))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.files_show(id, FileSource::Remote, cx);
                })),
            );
        Some(switch.into_any_element())
    }

    /// The command row: where the files are, upload, the filter, "⋯", and close. `tabs` are the names of the tools sharing this dock column.
    pub(in crate::app::view) fn files_toolbar_controls(
        &self,
        id: SessionId,
        tabs: Option<Div>,
        room: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let in_drawer = self.files_hosted_in_bottom_drawer();
        let back = (!in_drawer)
            .then(|| self.right_dock_back_to_terminal_button(cx))
            .flatten();
        let named = tabs.is_some() && self.dock_tabs_named(DockTool::Files);
        let extra = metrics.scale(
            match &tabs {
                Some(_) if named => DOCK_TABS_ROOM,
                Some(_) => DOCK_ICONS_ROOM,
                None => 0.0,
            } + if back.is_some() { BACK_ROOM } else { 0.0 },
        );
        let needs = self.files_bar_needs(id, !in_drawer, extra);
        let fit = BarFit::of(room, &needs);
        self.files_bar.fit.set(fit);

        let drawn = self.files_sources_drawn(id);
        // The keyboard's stops of this row are listed with the last column on screen.
        let home = drawn.last().copied().unwrap_or(FileSource::Remote);
        let failed = drawn.contains(&FileSource::Remote) && self.files_remote_failed(id);
        let follow_in_bar = fit.follow_in_bar;
        let filterable = self.files_can_filter(id);
        let switch = self.files_source_switch(id, fit.switch, cx);
        let upload = if fit.upload_words {
            self.icon_text_button(
                SharedString::from("files.upload"),
                Icon::Upload,
                strings.transfers_upload,
                Variant::Ghost,
                cx,
                move |view, cx| view.files_bar_upload(id, cx),
            )
        } else {
            self.files_bar_icon(
                "files.upload",
                Icon::Upload,
                strings.transfers_upload,
                false,
                cx,
                move |view, _, cx| view.files_bar_upload(id, cx),
            )
        }
        .track_focus(&self.files_toolbar_upload_focus)
        .focus(files_focus_ring);
        let more_at = self.files_bar.more_at.clone();
        let menu_open = self
            .files_menu
            .as_ref()
            .is_some_and(|menu| menu.toolbar && menu.session == id);
        let more = div()
            .flex_none()
            .on_children_prepainted(move |bounds, _window, _cx| {
                if let Some(button) = bounds.first() {
                    more_at.set(button.bottom_left());
                }
            })
            .child(
                self.files_bar_icon(
                    "files.more",
                    Icon::More,
                    words.more_actions,
                    menu_open,
                    cx,
                    move |view, _, cx| view.files_open_more(id, cx),
                )
                .track_focus(&self.files_bar.more_focus)
                .focus(files_focus_ring),
            );

        div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .when(!in_drawer, |row| row.flex_1().min_w_0())
            .when(in_drawer, |row| row.flex_none())
            .debug_selector(|| "files.toolbar".to_owned())
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if view.files_key(id, home, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .children(tabs)
            .children(switch)
            .when(!in_drawer && !named, |row| row.child(div().flex_1()))
            .when(follow_in_bar, |row| {
                row.child(self.files_follow_button(id, cx))
            })
            .child(upload)
            .when(failed, |row| {
                row.child(
                    self.files_bar_icon(
                        "files.download",
                        Icon::Download,
                        strings.transfers_download,
                        false,
                        cx,
                        move |view, _, cx| view.files_ask_download(id, None, cx),
                    )
                    .track_focus(&self.files_toolbar_download_focus)
                    .focus(files_focus_ring),
                )
            })
            .when(filterable, |row| {
                row.child(
                    self.files_bar_icon(
                        "files.filter.toggle",
                        Icon::Filter,
                        words.filter_toggle,
                        self.files_filter_expanded(id),
                        cx,
                        move |view, window, cx| view.files_toggle_filter(id, window, cx),
                    )
                    .track_focus(&self.files_bar.filter_focus)
                    .focus(files_focus_ring),
                )
            })
            .child(more)
            .children(back)
            .when(!in_drawer && !fit.close_folded, |row| {
                row.child(self.files_bar_icon(
                    "files.panel.close",
                    Icon::Close,
                    words.close_panel,
                    false,
                    cx,
                    move |view, window, cx| view.files_bar_close(id, window, cx),
                ))
            })
    }

    /// The switch that makes the remote column follow the shell's directory (R15).
    ///
    /// Its three states differ in shape as well as in colour: following is the filled
    /// icon, paused adds a pause mark, and a directory that could not be read adds the
    /// warning triangle. The tooltip says why, and pressing it is the way out of each.
    fn files_follow_button(&self, id: SessionId, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let on = self.files.follows(id);
        let unreadable = matches!(
            self.files.follow_note(id),
            Some(FollowNote::Unreadable { .. })
        );
        let (state, ink, mark) = if unreadable {
            (
                "unreadable",
                Tone::Warning.text(),
                Some(Icon::AlertTriangle),
            )
        } else if on {
            ("on", theme::swatch(palette::ACCENT_ON_TINT), None)
        } else {
            (
                "paused",
                theme::swatch(palette::TEXT_SECONDARY),
                Some(Icon::Pause),
            )
        };
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let icon = |icon| icons::icon(icon, metrics.small_icon_size(), ink);
        div()
            .id("files.follow")
            .debug_selector(|| "files.follow".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.hit_target())
            .rounded(metrics.radius_medium())
            .cursor_pointer()
            .when(on && !unreadable, |button| {
                button.bg(theme::swatch(palette::ACCENT_TINT))
            })
            .when(!on || unreadable, |button| {
                button.hover(move |style| style.bg(hover))
            })
            .track_focus(&self.files_follow_focus)
            .focus(files_focus_ring)
            .tooltip(components::tooltip(SharedString::from(
                self.files_follow_tooltip(id),
            )))
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, _window, cx| {
                    if !event.is_keyboard() {
                        view.files_set_follow(id, !on, cx);
                    }
                }),
            )
            .child(
                div()
                    .debug_selector(move || format!("files.follow.{state}"))
                    .child(icon(mark.unwrap_or(Icon::Follow))),
            )
    }

    /// One column's path row: up, the path, refresh, and the follow switch.
    pub(super) fn files_path_bar(
        &self,
        id: SessionId,
        source: FileSource,
        browser: &shellune_core::FileBrowser,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let remote = source == FileSource::Remote;
        let unavailable = remote && self.files_failed_for_want_of_sftp(id);
        let path = browser.path().filter(|_| !unavailable);
        let header_id = files_element_id(source, "header");
        let host_id = files_element_id(source, "host");
        // This computer's path already starts with its name. The server's starts with
        // "/", so its name is written where both columns are on screen, and wherever
        // there is no path to read.
        let name = (path.is_none() || (remote && self.files_side_by_side())).then(|| {
            let name = if remote {
                browser.host()
            } else {
                copy::ux().files_this_computer
            };
            let tip = format!("{name}\n{}", browser.target());
            div()
                .id(host_id.clone())
                .debug_selector(move || host_id.to_string())
                .flex_none()
                .max_w(gpui::relative(SOURCE_NAME_SHARE))
                .truncate()
                .text_size(metrics.label_size())
                .font_weight(metrics.medium_weight())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(SharedString::from(tip)))
                .child(SharedString::from(name.to_owned()))
        });
        let nav_button = |icon: Icon,
                          label: &'static str,
                          suffix: &'static str,
                          enabled: bool,
                          back: bool|
         -> gpui::AnyElement {
            let button_id = files_element_id(source, suffix);
            let selector = button_id.to_string();
            components::icon_only_button_with_state(
                icon,
                if enabled {
                    components::ControlState::Resting
                } else {
                    components::ControlState::Disabled
                },
                metrics,
            )
            .id(button_id)
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(label))
            .when(enabled, |button| {
                button.on_click(cx.listener(move |view, _event, _window, cx| {
                    if back {
                        view.files_back(id, source, cx);
                    } else {
                        view.files_forward(id, source, cx);
                    }
                }))
            })
            .into_any_element()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::SNUG))
            .when(!self.files_bar.head_folded.get(), |row| {
                row.py(metrics.space(spacing::HAIRLINE))
            })
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(move || header_id.to_string())
            .child(nav_button(
                Icon::ChevronLeft,
                words.back,
                "back",
                self.files.can_back_in(id, source),
                true,
            ))
            .child(nav_button(
                Icon::ChevronRight,
                words.forward,
                "forward",
                self.files.can_forward_in(id, source),
                false,
            ))
            .when(!unavailable, |row| {
                row.child(self.row_icon_button(
                    files_element_id(source, "up"),
                    Icon::ArrowUp,
                    strings.files_up,
                    false,
                    cx,
                    move |view, cx| view.files_up(id, source, cx),
                ))
            })
            .children(name)
            .child(match path {
                Some(path) => self.files_crumbs(id, source, path, cx),
                None => div().flex_1(),
            })
            .child(self.row_icon_button(
                files_element_id(source, "refresh"),
                Icon::Refresh,
                strings.files_refresh,
                false,
                cx,
                move |view, cx| view.files_refresh(id, source, cx),
            ))
            .when(
                remote && !unavailable && !self.files_bar.fit.get().follow_in_bar,
                |row| row.child(self.files_follow_button(id, cx)),
            )
    }

    /// The path as breadcrumbs that each go back up to that folder (ADR-7).
    ///
    /// One line, always. A deep path keeps its root and the folders nearest the current
    /// one, and the ancestors between them fold into "…", which opens the path to edit;
    /// every segment is bounded, ends in an ellipsis and carries its full path in a
    /// tooltip (R6, R8).
    fn files_crumbs(
        &self,
        id: SessionId,
        source: FileSource,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let path_id = files_element_id(source, "path");
        let shown_path = display_path(source, path);
        let crumbs = path_crumbs(path);
        let mut row = div()
            .flex()
            .flex_1()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .gap(metrics.space(spacing::HALF))
            // An address field: the path is what the list under it shows.
            .h(metrics.hit_target())
            .px(metrics.space(spacing::HAIRLINE))
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .debug_selector(move || path_id.to_string());
        let last = crumbs.len().saturating_sub(1);
        let folded = if crumbs.len() > CRUMBS_SHOWN_WHOLE {
            1..crumbs.len() - CRUMBS_KEPT_NEAR
        } else {
            0..0
        };
        for (index, crumb) in crumbs.iter().enumerate() {
            if folded.contains(&index) {
                if index == folded.start {
                    let more_id = files_element_id(source, "crumb.more");
                    let hidden = crumbs[folded.clone()]
                        .last()
                        .map(|crumb| crumb.path.clone())
                        .unwrap_or_default();
                    row = row
                        .child(components::crumb_separator(metrics).flex_none())
                        .child(
                            components::crumb(false, metrics)
                                .id(more_id.clone())
                                .debug_selector(move || more_id.to_string())
                                .tooltip(components::tooltip(SharedString::from(hidden)))
                                .on_click(cx.listener(move |view, _event, _window, cx| {
                                    view.files_ask_goto(id, source, cx);
                                }))
                                .child("…"),
                        );
                }
                continue;
            }
            let crumb_path = crumb.path.clone();
            let label = if index == 0 && source == FileSource::Local {
                self.strings().files_local_root.to_owned()
            } else {
                crumb.label.clone()
            };
            let crumb_id = files_element_id(source, &format!("crumb.{index}"));
            if index > 0 {
                row = row.child(components::crumb_separator(metrics).flex_none());
            }
            let tip = if index == last {
                shown_path.clone()
            } else {
                crumb.path.clone()
            };
            row = row.child(
                components::crumb(index == last, metrics)
                    .id(crumb_id.clone())
                    .debug_selector(move || crumb_id.to_string())
                    .max_w(metrics.scale(CRUMB_ROOM))
                    // The buttons after the path keep their place, so every folder of a
                    // long path gives way; the root is too short to.
                    .when(index > 0, |crumb| crumb.flex_shrink())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.files_go(id, source, &crumb_path, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(label)),
                    ),
            );
        }
        row
    }
}
